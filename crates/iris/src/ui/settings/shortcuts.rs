//! Interactive keyboard shortcut settings tab: 4 `KeymapScheme` switcher,
//! keystroke recorder interceptor, scope conflict alerts, and rebindable rows.

use std::collections::BTreeSet;
use std::rc::Rc;

use gpui::{
    AnyElement, App, ClipboardItem, Context, Div, Entity, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, ParentElement, Rgba, SharedString, StatefulInteractiveElement,
    Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_app::{
    AppModel, ShortcutRecordMode, ShortcutRecordOutcome, WorkbenchController,
    WorkbenchDomainChanges,
};
use iris_core::keymap::{self, ConflictTarget, KeymapScheme, ShortcutConflict};
use iris_core::locale::UiLocale;
use iris_core::portable_import::PortableProfileFile;

use super::super::kit::form::{chip_button, segmented};
use super::super::kit::text_field::{TextFieldKind, TextFieldSpec, render_text_field};
use super::super::kit::{
    ButtonSize, IconSize, badge_pill, ellipsis_text, hstack, icon, icon_px, section_label,
    stable_element_id, text_label, tip_in, vstack,
};
use super::super::state::{
    RESET_ALL_SHORTCUTS, RecordingShortcut, SettingsTab, ShortcutFilter, settings_keys,
};
use super::super::strings::actions as action_strings;
use super::super::strings::presets as p_str;
use super::super::strings::settings::{self as s_str, workspace as s_ws};
use super::super::views::model_listener;
use super::super::window_manager::WindowManager;
use super::super::{SearchQuery, WindowShell};
use super::confirm_button;
use crate::assets::Icon;
use crate::platform::IS_MACOS;
use crate::theme::{ThemeFonts, ThemeTokens};

pub(in crate::ui) fn scope_short_label(entry: &keymap::ActionEntry, loc: UiLocale) -> &'static str {
    s_ws::shortcut_scope_label(loc, entry.scope_mask(), entry.context.contains("Viewport"))
}

impl RecordingShortcut {
    fn record_key(
        &self,
        workbench: &mut WorkbenchController,
        ev: &KeyDownEvent,
        inactive: &BTreeSet<String>,
    ) -> ShortcutRecordOutcome {
        let mods = ev.keystroke.modifiers;
        // GPUI distinguishes the Fn modifier from F-keys and navigation keys.
        // The portable format cannot store Fn. Repeats after releasing it
        // must not bind the remaining key either.
        if mods.function || ev.is_held {
            return ShortcutRecordOutcome::Ignored;
        }
        workbench.record_shortcut_keystroke(
            &self.target_id,
            &self.mode,
            &ev.keystroke.key,
            mods.platform,
            mods.control,
            mods.alt,
            mods.shift,
            IS_MACOS,
            inactive,
        )
    }
}

impl WindowShell {
    fn inactive_shortcut_targets(&self) -> BTreeSet<String> {
        self.keymap()
            .dynamic_targets()
            .filter(|id| !self.shortcut_target_available(id))
            .map(str::to_owned)
            .collect()
    }

    // A rebind can also mean a plugin or preset became available. Only direct
    // shortcut saves own the keymap section of an outstanding backup import.
    fn apply_saved_shortcuts(
        &mut self,
        changes: WorkbenchDomainChanges,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        WindowManager::profile_imports(cx).saved(&[PortableProfileFile::Keymap]);
        self.apply_workbench_changes(changes, Some(window), cx);
    }

    fn shortcut_save_failed(&mut self, cx: &mut Context<Self>) {
        self.show_toast(s_ws::shortcut_save_failed(self.ui_locale()), cx);
    }

    fn stop_recording_shortcut(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overlays.recording_shortcut = None;
        self.reconcile_input_focus(window, cx);
    }

    pub(in crate::ui) fn reconcile_shortcut_edits(
        &mut self,
        keymap_changed: bool,
        cx: &mut Context<Self>,
    ) {
        if self
            .overlays
            .reconcile_shortcut_edits(keymap_changed, |id| {
                resolve_shortcut_target(&self.app, id).is_some()
            })
        {
            self.notify_ui(cx);
        }
    }

    fn select_shortcut_filter(
        &mut self,
        filter: ShortcutFilter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.overlays.shortcut_filter = filter;
        self.clear_form_key_here(window, cx);
        self.stop_recording_shortcut(window, cx);
        self.overlays.reset_settings_scroll();
        self.notify_ui(cx);
    }

    fn toggle_shortcut_recording(
        &mut self,
        row: &ShortcutRow,
        mode: ShortcutRecordMode,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_settings_window(w)
            || self.overlays.dialog_in_settings
            || self.has_trusted_modal()
            || self.overlays.settings_tab != SettingsTab::Shortcuts
            || !row.is_current(self)
        {
            return;
        }
        let next = RecordingShortcut {
            target_id: row.target_id.clone(),
            mode,
        };
        if self.overlays.recording_shortcut.as_ref() == Some(&next) {
            self.stop_recording_shortcut(w, cx);
        } else {
            self.begin_overlay_focus(w, cx);
            self.overlays.shortcut_conflict = None;
            self.overlays.recording_shortcut = Some(next);
            self.text_inputs.recorder_focus.focus(w, cx);
        }
        self.notify_ui(cx);
    }

    pub(super) fn handle_shortcut_recorder_key(
        &mut self,
        ev: &KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.text_inputs.recorder_focus.is_focused(w) {
            return;
        }
        let Some(rec) = self.overlays.recording_shortcut.as_ref() else {
            return;
        };
        if !self.shortcut_target_available(&rec.target_id) {
            self.stop_recording_shortcut(w, cx);
            self.overlays.shortcut_conflict = None;
            cx.stop_propagation();
            self.notify_ui(cx);
            return;
        }
        let inactive = self.inactive_shortcut_targets();
        match rec.record_key(self.app.workbench_mut(), ev, &inactive) {
            ShortcutRecordOutcome::Ignored => {
                if ev.keystroke.modifiers.function && !ev.is_held {
                    self.show_toast(s_ws::shortcut_fn_unsupported(self.ui_locale()), cx);
                }
                cx.stop_propagation();
                return;
            }
            ShortcutRecordOutcome::Cancelled => {
                self.stop_recording_shortcut(w, cx);
                self.overlays.shortcut_conflict = None;
                cx.stop_propagation();
                self.notify_ui(cx);
                return;
            }
            ShortcutRecordOutcome::PassThroughReserved(_) => return,
            ShortcutRecordOutcome::Conflict(pending) => {
                self.overlays.shortcut_conflict = Some(pending);
                self.notify_ui(cx);
            }
            ShortcutRecordOutcome::SaveFailed => self.shortcut_save_failed(cx),
            ShortcutRecordOutcome::Bound { display, changes } => {
                let loc = self.ui_locale();
                self.stop_recording_shortcut(w, cx);
                self.overlays.shortcut_conflict = None;
                self.apply_saved_shortcuts(changes, w, cx);
                self.show_toast(s_ws::shortcut_bound_toast(loc, &display), cx);
            }
        }
        cx.stop_propagation();
    }
}

type ActionGroups = Vec<(keymap::ActionCategory, Vec<&'static keymap::ActionEntry>)>;

static GROUPED_ACTIONS: std::sync::LazyLock<ActionGroups> = std::sync::LazyLock::new(|| {
    let mut categories: ActionGroups = Vec::new();
    for entry in keymap::actions() {
        if let Some((_, list)) = categories.iter_mut().find(|(c, _)| *c == entry.category) {
            list.push(entry);
        } else {
            categories.push((entry.category, vec![entry]));
        }
    }
    categories
});

/// Built-in keymap actions grouped by category, in first-seen order.
fn grouped_actions() -> &'static [(keymap::ActionCategory, Vec<&'static keymap::ActionEntry>)] {
    &GROUPED_ACTIONS
}

/// Resolve a shortcut target to its display name only while the action is available.
fn resolve_shortcut_target(app: &AppModel, rec: &str) -> Option<String> {
    let loc = app.active_ui_locale();
    if keymap::find_action(rec).is_some() {
        Some(super::super::strings::actions::action_title(loc, rec).to_string())
    } else if let Some(preset_id) = rec.strip_prefix("preset:") {
        app.find_preset(preset_id)
            .map(|p| p_str::preset_display_name(loc, &p))
    } else if let Some(rest) = rec.strip_prefix("plugin:") {
        app.plugins()
            .window()
            .commands()
            .into_iter()
            .find(|(pid, _, spec)| {
                rest.strip_prefix(*pid)
                    .and_then(|tail| tail.strip_prefix(':'))
                    == Some(spec.id.as_str())
            })
            .map(|(_, pname, spec)| format!("{pname} · {}", spec.title))
    } else {
        None
    }
}

/// Section title with the underline shared by every shortcut group.
fn rows_section(label: impl Into<SharedString>, t: ThemeTokens) -> Div {
    div().w_full().flex().flex_col().gap(px(4.)).child(
        section_label(label, t)
            .pb(px(4.))
            .border_b_1()
            .border_color(t.line),
    )
}

/// Inline notice strip used for the recording and conflict banners.
fn banner(border: Rgba, bg: Rgba, t: ThemeTokens) -> Div {
    div()
        .w_full()
        .px(px(10.))
        .py(px(7.))
        .rounded(t.radius_md)
        .bg(bg)
        .border_1()
        .border_color(border)
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .gap_y(px(6.))
}

fn scheme_header(
    model: &Entity<WindowShell>,
    cur_scheme: KeymapScheme,
    has_any_overrides: bool,
    confirm_reset_all: bool,
    #[cfg(any(debug_assertions, feature = "devtools"))] probe_scheme: bool,
    loc: UiLocale,
    t: ThemeTokens,
) -> impl IntoElement {
    let reset_enabled = has_any_overrides || confirm_reset_all;
    let tip_label = if confirm_reset_all {
        s_str::confirm_again(loc)
    } else {
        s_ws::reset_all_shortcuts_btn(loc)
    };
    let reset_all_btn = confirm_button(
        RESET_ALL_SHORTCUTS,
        s_ws::reset_all_shortcuts_btn(loc),
        confirm_reset_all,
        ButtonSize::Sm,
        loc,
        t,
    )
    .disabled_with_tip(
        !reset_enabled,
        s_ws::shortcuts_already_default(loc),
        crate::ui::kit::tip_in(t, tip_label, None),
    )
    .on_click(model_listener(model, |this, _, w, cx| {
        if !this.keymap().has_overrides() && !this.is_confirming(RESET_ALL_SHORTCUTS) {
            return;
        }
        if !this.confirm_destructive(RESET_ALL_SHORTCUTS, cx) {
            return;
        }
        this.stop_recording_shortcut(w, cx);
        this.overlays.shortcut_conflict = None;
        let Some(wb) = this.app.workbench_mut().reset_all_shortcuts() else {
            this.shortcut_save_failed(cx);
            return;
        };
        this.apply_saved_shortcuts(wb, w, cx);
        let cur = this.ui_locale();
        this.show_toast(s_ws::reset_all_shortcuts_toast(cur), cx);
    }));

    let title_row = div()
        .w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .gap_y(px(4.))
        .child(text_label(s_ws::shortcuts_heading(loc), t.text_md, t.text).flex_none())
        .child(
            hstack(6.)
                .flex_shrink_0()
                .max_w_full()
                .flex_wrap()
                .child(
                    chip_button("export-keymap-json", s_str::export_json_btn(loc), false, t)
                        .on_click(model_listener(model, |this, _, _, cx| {
                            match this.app.workbench().export_keymap_json() {
                                Ok(json) => {
                                    cx.write_to_clipboard(ClipboardItem::new_string(json));
                                    let cur = this.ui_locale();
                                    this.show_toast(s_ws::keymap_exported_toast(cur), cx);
                                }
                                Err(err) => this.show_error_toast(err, cx),
                            }
                        })),
                )
                .child(
                    chip_button("import-keymap-json", s_str::import_json_btn(loc), false, t)
                        .on_click(model_listener(model, |this, _, w, cx| {
                            let cur = this.ui_locale();
                            let Some(raw) = cx.read_from_clipboard().and_then(|c| c.text()) else {
                                this.show_error_toast(s_str::clipboard_no_text(cur), cx);
                                return;
                            };
                            match this.app.workbench_mut().import_keymap_json(&raw) {
                                Ok((count, wb)) => {
                                    this.stop_recording_shortcut(w, cx);
                                    this.overlays.shortcut_conflict = None;
                                    this.apply_saved_shortcuts(wb, w, cx);
                                    this.show_toast(s_ws::keymap_imported_toast(cur, count), cx);
                                }
                                Err(err) => this.show_error_toast(err, cx),
                            }
                        })),
                )
                .child(reset_all_btn),
        );
    let schemes: Vec<_> = KeymapScheme::ALL
        .iter()
        .map(|&s| {
            (
                super::super::strings::actions::keymap_scheme_label(loc, s),
                s,
            )
        })
        .collect();
    let switcher = segmented(
        "keymap-scheme",
        &schemes,
        cur_scheme,
        t,
        model,
        |this, scheme, w, cx| {
            this.stop_recording_shortcut(w, cx);
            this.overlays.shortcut_conflict = None;
            let Some(wb) = this.app.workbench_mut().set_keymap_scheme(scheme) else {
                this.shortcut_save_failed(cx);
                return;
            };
            this.apply_saved_shortcuts(wb, w, cx);
            let cur = this.ui_locale();
            let name = super::super::strings::actions::keymap_scheme_label(cur, scheme);
            this.show_toast(s_ws::keymap_scheme_switched_toast(cur, name), cx);
        },
    );
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let switcher = switcher.when(probe_scheme, |d| {
        d.relative().child(super::settings_probe(model, 1))
    });
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(6.))
        .pb(px(8.))
        .border_b_1()
        .border_color(t.line)
        .child(title_row)
        .child(switcher)
        .child(
            ellipsis_text(super::super::strings::actions::keymap_scheme_description(
                loc, cur_scheme,
            ))
            .w_full()
            .text_size(t.text_xs)
            .text_color(t.text_faint),
        )
}

fn recording_banner(
    model: &Entity<WindowShell>,
    rec: RecordingShortcut,
    rec_label: String,
    loc: UiLocale,
    t: ThemeTokens,
) -> impl IntoElement {
    let is_add = rec.mode == ShortcutRecordMode::Add;
    let banner_text = if is_add {
        s_ws::recording_add_banner_text(loc, &rec_label)
    } else {
        s_ws::recording_banner_text(loc, &rec_label)
    };
    let binding = (&rec.target_id, &rec.mode);
    let cancel = chip_button(
        stable_element_id("cancel-rec-banner", binding),
        s_str::cancel_label(loc),
        false,
        t,
    );
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let cancel = cancel.relative().child(super::settings_probe(model, 2));
    banner(t.accent, t.selected, t)
        .child(
            div()
                .flex_1()
                .min_w(px(160.))
                .text_size(t.text_sm)
                .text_color(t.text)
                .child(banner_text),
        )
        .child(
            hstack(6.)
                .flex_shrink_0()
                .max_w_full()
                .flex_wrap()
                .when(!is_add, |d| {
                    let rec = rec.clone();
                    d.child(
                        chip_button(
                            stable_element_id("unbind-rec-banner", binding),
                            s_ws::unbind_btn(loc),
                            false,
                            t,
                        )
                        .on_click(model_listener(
                            model,
                            move |this, _, w, cx| {
                                if this.overlays.recording_shortcut.as_ref() != Some(&rec) {
                                    return;
                                }
                                this.stop_recording_shortcut(w, cx);
                                this.overlays.shortcut_conflict = None;
                                let wb = match &rec.mode {
                                    ShortcutRecordMode::Replace(Some(key)) => this
                                        .app
                                        .workbench_mut()
                                        .remove_shortcut_binding(&rec.target_id, key),
                                    ShortcutRecordMode::Replace(None) => {
                                        this.app.workbench_mut().unbind_shortcut(&rec.target_id)
                                    }
                                    ShortcutRecordMode::Add => return,
                                };
                                let Some(wb) = wb else {
                                    this.shortcut_save_failed(cx);
                                    return;
                                };
                                this.apply_saved_shortcuts(wb, w, cx);
                                let cur = this.ui_locale();
                                this.show_toast(s_ws::unbound_shortcut_toast(cur), cx);
                            },
                        )),
                    )
                })
                .child(
                    cancel.on_click(model_listener(model, move |this, _, w, cx| {
                        if this.overlays.recording_shortcut.as_ref() != Some(&rec) {
                            return;
                        }
                        this.overlays.shortcut_conflict = None;
                        this.stop_recording_shortcut(w, cx);
                        this.notify_ui(cx);
                    })),
                ),
        )
}

fn conflict_banner(
    model: &Entity<WindowShell>,
    app: &AppModel,
    conflict: ShortcutConflict,
    loc: UiLocale,
    t: ThemeTokens,
) -> impl IntoElement {
    let display = conflict.display();
    let override_id = stable_element_id("override-conflict-banner", &conflict);
    let label = resolve_shortcut_target(app, conflict.target_id());
    let title = match &label {
        Some(label) if conflict.can_override() => {
            s_ws::shortcut_conflict_msg(loc, &display, label, conflict.affected().len())
        }
        Some(_) => s_ws::shortcut_reserved_msg(loc, &display),
        None => s_ws::shortcut_inactive_target(loc).to_string(),
    };
    let rows = conflict
        .affected()
        .iter()
        .map(|item| {
            let id = match &item.target {
                ConflictTarget::Action(id) => Some((*id).to_owned()),
                ConflictTarget::Plugin(id) => Some(format!("plugin:{id}")),
                ConflictTarget::Preset(id) => Some(format!("preset:{id}")),
                ConflictTarget::Reserved(_) => None,
            };
            let mut name = super::super::strings::actions::describe_conflict(loc, &item.target);
            let can_locate = !item.inactive
                && id
                    .as_ref()
                    .is_some_and(|id| resolve_shortcut_target(app, id).is_some());
            if id.is_some() && !can_locate {
                name.push_str(" · ");
                name.push_str(s_ws::shortcut_inactive_target(loc));
            }
            hstack(6.)
                .w_full()
                .flex_none()
                .child(
                    text_label(
                        s_ws::shortcut_impact(loc, item, &name, IS_MACOS),
                        t.text_sm,
                        t.text,
                    )
                    .flex_1()
                    .min_w_0(),
                )
                .when_some(id.filter(|_| can_locate), |d, needle| {
                    d.child(
                        chip_button(
                            stable_element_id("locate-conflict-banner", &item.target),
                            s_ws::locate_conflict_btn(loc),
                            false,
                            t,
                        )
                        .on_click(model_listener(
                            model,
                            move |this, _, w, cx| {
                                this.stop_recording_shortcut(w, cx);
                                this.overlays.shortcut_filter = ShortcutFilter::All;
                                this.overlays.reset_settings_scroll();
                                this.set_form_value(settings_keys::SHORTCUT_FILTER, needle.clone());
                                this.notify_ui(cx);
                            },
                        )),
                    )
                })
        })
        .collect::<Vec<_>>();

    banner(t.danger, t.window_bg, t)
        .child(
            vstack(4.)
                .w_full()
                .child(text_label(title, t.text_sm, t.danger))
                .child(
                    vstack(4.)
                        .id("shortcut-conflict-list")
                        .w_full()
                        .max_h(px(138.))
                        .overflow_y_scroll()
                        .children(rows),
                ),
        )
        .child(
            hstack(6.)
                .max_w_full()
                .flex_wrap()
                .when(conflict.can_override() && label.is_some(), |d| {
                    let confirm =
                        chip_button(override_id, s_ws::override_conflict_btn(loc), true, t);
                    #[cfg(any(debug_assertions, feature = "devtools"))]
                    let confirm = confirm.relative().child(super::settings_probe(model, 1));
                    d.child(
                        confirm.on_click(model_listener(model, move |this, _, w, cx| {
                            if this.overlays.shortcut_conflict.as_ref() != Some(&conflict) {
                                return;
                            }
                            if !this.shortcut_target_available(conflict.target_id()) {
                                this.stop_recording_shortcut(w, cx);
                                this.overlays.shortcut_conflict = None;
                                this.notify_ui(cx);
                                return;
                            }
                            let cur = this.ui_locale();
                            let inactive = this.inactive_shortcut_targets();
                            match this
                                .app
                                .workbench_mut()
                                .confirm_shortcut(&conflict, &inactive)
                            {
                                ShortcutRecordOutcome::Bound { display, changes } => {
                                    this.stop_recording_shortcut(w, cx);
                                    this.overlays.shortcut_conflict = None;
                                    this.apply_saved_shortcuts(changes, w, cx);
                                    this.show_toast(
                                        s_ws::overrode_shortcut_toast(cur, &display),
                                        cx,
                                    );
                                }
                                ShortcutRecordOutcome::Conflict(revised) => {
                                    this.overlays.shortcut_conflict = Some(revised);
                                    this.show_toast(s_ws::shortcut_conflicts_changed(cur), cx);
                                    this.notify_ui(cx);
                                }
                                ShortcutRecordOutcome::SaveFailed => this.shortcut_save_failed(cx),
                                _ => {
                                    this.stop_recording_shortcut(w, cx);
                                    this.overlays.shortcut_conflict = None;
                                    this.notify_ui(cx);
                                }
                            }
                        })),
                    )
                })
                .child(
                    chip_button("dismiss-conflict-banner", s_ws::dismiss_btn(loc), false, t)
                        .on_click(model_listener(model, |this, _, _, cx| {
                            this.overlays.shortcut_conflict = None;
                            this.notify_ui(cx);
                        })),
                ),
        )
}

/// Store the exact label used by both filtering and the binding button.
#[derive(Debug, Eq, Hash, PartialEq)]
struct ShortcutKey {
    raw: String,
    label: SharedString,
}

impl ShortcutKey {
    fn new(key: &str, is_macos: bool) -> Self {
        let label = keymap::format_keystroke_display(key, is_macos);
        Self {
            raw: key.to_owned(),
            label: if label.is_empty() {
                key.to_owned().into()
            } else {
                label.into()
            },
        }
    }
}

fn matches_shortcut_filter(
    query: &mut SearchQuery,
    target_id: &str,
    title: &str,
    keywords: &str,
    keys: &[ShortcutKey],
) -> bool {
    query.matches(
        [title, target_id, keywords].into_iter().chain(
            keys.iter()
                .flat_map(|key| [key.raw.as_str(), key.label.as_ref()]),
        ),
    )
}

/// Renders active recording and conflict banners pinned above `#settings-scroll`.
pub(super) fn render_pinned_banners(
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) -> Option<AnyElement> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let recording = m.overlays.recording_shortcut.clone();
    let conflict_info = m.overlays.shortcut_conflict.clone();
    if recording.is_none() && conflict_info.is_none() {
        return None;
    }
    let rec_banner = recording.and_then(|rec| {
        let label = resolve_shortcut_target(&m.app, &rec.target_id)?;
        Some(recording_banner(model, rec, label, loc, t))
    });
    Some(
        vstack(8.)
            .w_full()
            .when_some(rec_banner, |d, b| d.child(b))
            .when_some(conflict_info, |d, info| {
                d.child(conflict_banner(model, &m.app, info, loc, t))
            })
            .into_any_element(),
    )
}

const SC_GAP_ROW: f32 = 10.;
const SC_GAP_COMPACT: f32 = 6.;
const SC_PAD_TIGHT: f32 = 2.;
const SC_LABEL_MIN_W: f32 = 140.;
const SC_KEY_BTN_MIN_W: f32 = 68.;
const SC_PILL_KEY_MIN_W: f32 = 34.;

#[derive(Default)]
struct ShortcutFilterCounts {
    modified: usize,
    has_presets: bool,
    has_plugins: bool,
}

fn render_shortcut_filter_chips(
    model: &Entity<WindowShell>,
    all_groups: &[(keymap::ActionCategory, Vec<&'static keymap::ActionEntry>)],
    cur_filter: ShortcutFilter,
    counts: ShortcutFilterCounts,
    loc: UiLocale,
    t: ThemeTokens,
) -> impl IntoElement {
    let mut chips: Vec<(gpui::ElementId, SharedString, ShortcutFilter)> = vec![
        (
            "sc-filter-all".into(),
            s_ws::shortcut_filter_all(loc).into(),
            ShortcutFilter::All,
        ),
        (
            "sc-filter-modified".into(),
            s_ws::shortcut_filter_modified(loc, counts.modified).into(),
            ShortcutFilter::Modified,
        ),
    ];
    chips.extend(all_groups.iter().enumerate().map(|(ci, (cat, _))| {
        (
            ("sc-filter-cat", ci).into(),
            super::super::strings::actions::action_category_label(loc, *cat).into(),
            ShortcutFilter::Category(*cat),
        )
    }));
    if counts.has_presets {
        chips.push((
            "sc-filter-presets".into(),
            p_str::preset_shortcut_filter_chip(loc).into(),
            ShortcutFilter::Presets,
        ));
    }
    if counts.has_plugins {
        chips.push((
            "sc-filter-plugins".into(),
            s_ws::plugin_badge(loc).into(),
            ShortcutFilter::Plugins,
        ));
    }
    hstack(4.)
        .w_full()
        .flex_wrap()
        .gap_y(px(crate::theme::SPACE_XS))
        .children(chips.into_iter().map(|(id, label, filter)| {
            chip_button(id, label, cur_filter == filter, t)
                .on_click(model_listener(model, move |this, _, w, cx| {
                    this.select_shortcut_filter(filter, w, cx)
                }))
        }))
}

fn render_shortcut_filter_bar(
    model: &Entity<WindowShell>,
    filter_raw: &str,
    loc: UiLocale,
    window: &Window,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let row = hstack(SC_GAP_COMPACT);
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let row = row.relative().child(super::settings_probe(model, 3));
    row.w_full()
        .child(div().flex_1().min_w_0().child(render_text_field(
            model,
            TextFieldSpec {
                id: "shortcut-filter-input".into(),
                kind: TextFieldKind::Form {
                    key: settings_keys::SHORTCUT_FILTER.into(),
                    seed: None,
                    secret: false,
                    on_enter: None,
                },
                placeholder: s_ws::shortcut_filter_placeholder(loc, IS_MACOS).into(),
                height: t.control_h_sm,
                leading_icon: Some(Icon::Search),
                borderless: false,
            },
            Some(window),
            cx,
        )))
        .when(!filter_raw.is_empty(), |d| {
            d.child(
                chip_button("clear-shortcut-filter", s_str::clear_label(loc), false, t).on_click(
                    model_listener(model, |this, _, _, cx| {
                        this.set_form_value(settings_keys::SHORTCUT_FILTER, "");
                        this.notify_ui(cx);
                    }),
                ),
            )
        })
}

fn fixed_shortcut_labels(loc: UiLocale, query: &mut SearchQuery, is_macos: bool) -> Vec<String> {
    keymap::RESERVED_SHORTCUTS
        .iter()
        .map(|&(_, id)| id)
        .chain(std::iter::once("quit"))
        .filter_map(|id| {
            let key = keymap::fixed_binding(id, is_macos)?;
            let title = match id {
                "exit_fullscreen" => s_ws::fixed_shortcut_exit(loc),
                "reset_appearance" => s_ws::fixed_shortcut_appearance(loc),
                _ => super::super::strings::actions::action_title(loc, id),
            };
            let keywords = super::super::strings::actions::action_search_keywords(id);
            let display = keymap::format_keystroke_display(key, is_macos);
            query
                .matches([id, title, keywords, key, &display])
                .then(|| format!("{title}  {display}"))
        })
        .collect()
}

pub(super) fn settings_shortcuts(
    model: &Entity<WindowShell>,
    window: &Window,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let saved = m.live_keymap();
    let live = saved.bindings();
    let cur_scheme = m.keymap().scheme;
    let has_any_overrides = m.keymap().has_overrides();
    let confirm_reset_all = m.is_confirming(RESET_ALL_SHORTCUTS);
    let cur_filter = m.overlays.shortcut_filter;
    let recording = m.overlays.recording_shortcut.as_ref();
    let filter_raw = m.form_value(settings_keys::SHORTCUT_FILTER);
    let mut query = SearchQuery::new(filter_raw);
    let mut counts = ShortcutFilterCounts::default();
    let mut sections = Vec::new();
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let mut first_row = true;

    let mut visible_row =
        |group: ShortcutFilter, id: &str, title: &str, keywords: &str, badge: &'static str| {
            if matches!(group, ShortcutFilter::Presets | ShortcutFilter::Plugins)
                && !m.shortcut_target_available(id)
            {
                return None;
            }
            let modified = m.keymap().is_overridden(id);
            counts.modified += usize::from(modified);
            counts.has_presets |= group == ShortcutFilter::Presets;
            counts.has_plugins |= group == ShortcutFilter::Plugins;
            if cur_filter != ShortcutFilter::All
                && cur_filter != group
                && !(cur_filter == ShortcutFilter::Modified && modified)
            {
                return None;
            }
            let row = ShortcutRow::capture(id.to_owned(), m.keymap(), &live);
            if !matches_shortcut_filter(&mut query, id, title, keywords, &row.keys) {
                return None;
            }
            Some(render_shortcut_recorder_row(
                model,
                m,
                ShortcutRowSpec {
                    row,
                    title: title.to_owned(),
                    scope_tag: badge,
                    active_recording: recording,
                    #[cfg(any(debug_assertions, feature = "devtools"))]
                    probe_primary: matches!(group, ShortcutFilter::Category(_))
                        && std::mem::take(&mut first_row),
                },
                t,
                cx,
            ))
        };
    let mut section = |title: &'static str, rows: Vec<_>, extra_space: bool| {
        if !rows.is_empty() {
            sections.push(
                rows_section(title, t)
                    .when(extra_space, |d| d.pt(px(crate::theme::SPACE_XS)))
                    .children(rows),
            );
        }
    };
    let all_groups = grouped_actions();
    for (cat, actions) in all_groups {
        let rows = actions
            .iter()
            .filter_map(|entry| {
                visible_row(
                    ShortcutFilter::Category(*cat),
                    entry.id,
                    action_strings::action_title(loc, entry.id),
                    action_strings::action_search_keywords(entry.id),
                    scope_short_label(entry, loc),
                )
            })
            .collect();
        section(
            action_strings::action_category_label(loc, *cat),
            rows,
            false,
        );
    }
    let presets = m
        .app
        .all_presets()
        .into_iter()
        .filter_map(|p| {
            visible_row(
                ShortcutFilter::Presets,
                &format!("preset:{}", p.id),
                &p_str::preset_display_name(loc, &p),
                p_str::PRESET_SHORTCUT_KEYWORDS,
                p_str::preset_shortcut_badge(loc),
            )
        })
        .collect();
    section(p_str::preset_shortcuts_section(loc), presets, true);
    let plugins = m
        .plugins()
        .window()
        .commands()
        .into_iter()
        .filter_map(|(pid, pname, spec)| {
            visible_row(
                ShortcutFilter::Plugins,
                &format!("plugin:{pid}:{}", spec.id),
                &format!("{pname} · {}", spec.title),
                s_ws::PLUGIN_SHORTCUT_KEYWORDS,
                s_ws::plugin_badge(loc),
            )
        })
        .collect();
    section(s_ws::plugin_shortcuts_section(loc), plugins, true);

    let filter_chips = render_shortcut_filter_chips(model, all_groups, cur_filter, counts, loc, t);
    let fixed = if cur_filter == ShortcutFilter::All {
        fixed_shortcut_labels(loc, &mut query, IS_MACOS)
    } else {
        Vec::new()
    };
    let no_matches = fixed.is_empty() && sections.is_empty();
    let filter_bar = render_shortcut_filter_bar(model, filter_raw.trim(), loc, window, t, cx);
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let probe_scheme = recording.is_none() && m.overlays.shortcut_conflict.is_none();

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(SC_GAP_ROW))
        .child(scheme_header(
            model,
            cur_scheme,
            has_any_overrides,
            confirm_reset_all,
            #[cfg(any(debug_assertions, feature = "devtools"))]
            probe_scheme,
            loc,
            t,
        ))
        .child(
            vstack(SC_GAP_COMPACT)
                .w_full()
                .child(filter_bar)
                .child(filter_chips),
        )
        .when(no_matches, |d| {
            d.child(
                div()
                    .py(px(crate::theme::SPACE_LG))
                    .text_size(t.text_sm)
                    .text_color(t.text_faint)
                    .child(s_ws::shortcut_no_matches(loc)),
            )
        })
        .when(!fixed.is_empty(), |d| {
            d.child(
                rows_section(s_ws::fixed_shortcuts_heading(loc), t).child(
                    hstack(10.).w_full().flex_wrap().gap_y(px(4.)).children(
                        fixed
                            .into_iter()
                            .map(|label| text_label(label, t.text_sm, t.text_muted)),
                    ),
                ),
            )
        })
        .children(sections)
}

struct ShortcutRowSpec<'a> {
    row: ShortcutRow,
    title: String,
    scope_tag: &'static str,
    active_recording: Option<&'a RecordingShortcut>,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    probe_primary: bool,
}

/// GPUI carries a press across paints under the same element ID. The row's
/// stored overrides (including hidden slots) and live keys identify the edit.
#[derive(Debug, Eq, Hash, PartialEq)]
struct ShortcutRow {
    target_id: String,
    scheme: KeymapScheme,
    primary: Option<String>,
    extra: Option<Vec<String>>,
    keys: Vec<ShortcutKey>,
}

impl ShortcutRow {
    fn element_id(&self) -> gpui::ElementId {
        stable_element_id("shortcut-row", self)
    }

    fn capture(
        target_id: String,
        saved: &keymap::Keymap,
        live: &keymap::ResolvedBindings<'_>,
    ) -> Self {
        Self {
            scheme: saved.scheme,
            primary: saved.overrides.get(&target_id).cloned(),
            extra: saved.extra_bindings.get(&target_id).cloned(),
            keys: live
                .effective_keys(&target_id)
                .into_iter()
                .map(|raw| ShortcutKey::new(raw, IS_MACOS))
                .collect(),
            target_id,
        }
    }

    fn is_current(&self, m: &WindowShell) -> bool {
        m.shortcut_target_available(&self.target_id)
            && *self
                == Self::capture(
                    self.target_id.clone(),
                    m.keymap(),
                    &m.live_keymap().bindings(),
                )
    }
}

#[allow(clippy::too_many_arguments)]
fn render_record_add_pill(
    model: &Entity<WindowShell>,
    btn_id: &'static str,
    row: Rc<ShortcutRow>,
    recording: bool,
    overridden: bool,
    loc: UiLocale,
    ui_font: SharedString,
    t: ThemeTokens,
) -> gpui::Stateful<Div> {
    let label = if recording {
        s_ws::press_combo_placeholder(loc)
    } else {
        s_ws::unbound_label(loc)
    };
    div()
        .id(btn_id)
        .h(t.control_h_sm)
        .min_w(px(SC_KEY_BTN_MIN_W))
        .px(px(crate::theme::SPACE_SM))
        .flex()
        .items_center()
        .justify_center()
        .rounded(t.radius_sm)
        .cursor_pointer()
        .whitespace_nowrap()
        .font_family(ui_font)
        .text_size(t.text_sm)
        .bg(if recording { t.selected } else { t.window_bg })
        .border_1()
        .border_color(if recording || overridden {
            t.accent
        } else {
            t.line_strong
        })
        .text_color(if recording { t.accent } else { t.text_faint })
        .hover(|s| {
            if recording {
                s.bg(t.hover)
            } else {
                s.bg(t.hover).border_color(t.accent)
            }
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(model_listener(model, move |this, _, w, cx| {
            this.toggle_shortcut_recording(&row, ShortcutRecordMode::Add, w, cx);
        }))
        .child(label)
}

struct KeyPillSpec {
    row: Rc<ShortcutRow>,
    slot_idx: usize,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    probe: bool,
    is_recording_slot: bool,
    is_overridden: bool,
    loc: UiLocale,
}

fn render_shortcut_key_pill(
    model: &Entity<WindowShell>,
    spec: KeyPillSpec,
    fonts: &ThemeFonts,
    t: ThemeTokens,
) -> Div {
    let KeyPillSpec {
        row,
        slot_idx,
        #[cfg(any(debug_assertions, feature = "devtools"))]
        probe,
        is_recording_slot,
        is_overridden,
        loc,
    } = spec;
    let key_text = if is_recording_slot {
        SharedString::from(s_ws::press_combo_placeholder(loc))
    } else {
        row.keys[slot_idx].label.clone()
    };

    let edit_row = Rc::clone(&row);
    let close_size = (t.icon_sm - px(2.)).max(px(10.));
    let rm_w = px((f32::from(t.control_h_sm) - 2.).max(20.));

    let bind_key = div().id(("sc-key", slot_idx));
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let bind_key = bind_key.when(probe, |d| {
        d.relative().child(super::settings_probe(model, 0))
    });
    div()
        .h(t.control_h_sm)
        .flex_none()
        .flex()
        .items_center()
        .rounded(t.radius_sm)
        .overflow_hidden()
        .bg(if is_recording_slot {
            t.selected
        } else {
            t.window_bg
        })
        .border_1()
        .border_color(if is_recording_slot || is_overridden {
            t.accent
        } else {
            t.line_strong
        })
        .child(
            bind_key
                .h_full()
                .min_w(px(SC_PILL_KEY_MIN_W))
                .px(px(crate::theme::SPACE_SM))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .whitespace_nowrap()
                .font_family(if is_recording_slot {
                    fonts.ui.clone()
                } else {
                    fonts.mono.clone()
                })
                .text_size(t.text_sm)
                .text_color(if is_recording_slot { t.accent } else { t.text })
                .hover(|s| s.bg(t.hover))
                .active(|s| s.bg(t.selected))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(model_listener(model, move |this, _, w, cx| {
                    this.toggle_shortcut_recording(
                        &edit_row,
                        ShortcutRecordMode::Replace(Some(edit_row.keys[slot_idx].raw.clone())),
                        w,
                        cx,
                    );
                }))
                .child(key_text),
        )
        .child(
            div()
                .id(("sc-rm", slot_idx))
                .group("sc-rm-btn")
                .h_full()
                .w(rm_w)
                .border_l_1()
                .border_color(t.line)
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(|s| s.bg(t.hover))
                .active(|s| s.bg(t.selected))
                .tooltip(tip_in(t, s_ws::remove_shortcut_binding_tip(loc), None))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(model_listener(model, move |this, _, w, cx| {
                    if !row.is_current(this) {
                        return;
                    }
                    if this
                        .overlays
                        .recording_shortcut
                        .as_ref()
                        .is_some_and(|rec| rec.target_id == row.target_id)
                    {
                        this.stop_recording_shortcut(w, cx);
                    }
                    if this
                        .overlays
                        .shortcut_conflict
                        .as_ref()
                        .is_some_and(|c| c.target_id() == row.target_id)
                    {
                        this.overlays.shortcut_conflict = None;
                    }
                    let Some(wb) = this
                        .app
                        .workbench_mut()
                        .remove_shortcut_binding(&row.target_id, &row.keys[slot_idx].raw)
                    else {
                        this.shortcut_save_failed(cx);
                        return;
                    };
                    this.apply_saved_shortcuts(wb, w, cx);
                }))
                .child(
                    icon_px(Icon::Close, close_size, t.text_faint)
                        .group_hover("sc-rm-btn", |s| s.text_color(t.text)),
                ),
        )
}

fn render_shortcut_recorder_row(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    spec: ShortcutRowSpec<'_>,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let ShortcutRowSpec {
        row,
        title,
        scope_tag,
        active_recording,
        #[cfg(any(debug_assertions, feature = "devtools"))]
        probe_primary,
    } = spec;
    let loc = m.ui_locale();
    let fonts = ThemeFonts::of(cx);
    let row = Rc::new(row);
    let is_recording_row = active_recording.is_some_and(|rec| rec.target_id == row.target_id);
    let is_recording_add =
        is_recording_row && active_recording.is_some_and(|rec| rec.mode == ShortcutRecordMode::Add);
    let is_overridden = row.primary.is_some() || row.extra.is_some();
    let can_add_more = !row.keys.is_empty() && row.keys.len() < keymap::MAX_BINDINGS_PER_ACTION;

    let key_pills: Vec<Div> = row
        .keys
        .iter()
        .enumerate()
        .map(|(slot_idx, raw_key)| {
            let is_recording_slot = active_recording.is_some_and(|rec| {
                rec.target_id == row.target_id
                    && matches!(&rec.mode, ShortcutRecordMode::Replace(Some(key)) if key == &raw_key.raw)
            });
            render_shortcut_key_pill(
                model,
                KeyPillSpec {
                    row: Rc::clone(&row),
                    slot_idx,
                    #[cfg(any(debug_assertions, feature = "devtools"))]
                    probe: probe_primary && slot_idx == 0,
                    is_recording_slot,
                    is_overridden,
                    loc,
                },
                &fonts,
                t,
            )
        })
        .collect();

    div()
        .id(row.element_id())
        .w_full()
        .min_h(t.row_h)
        .py(px(SC_PAD_TIGHT))
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(SC_GAP_ROW))
        .gap_y(px(crate::theme::SPACE_XS))
        .child(
            div()
                .flex_1()
                .min_w(px(SC_LABEL_MIN_W))
                .flex()
                .items_center()
                .gap(px(SC_GAP_COMPACT))
                .child(
                    ellipsis_text(title)
                        .text_size(t.text_md)
                        .text_color(if is_recording_row {
                            t.text
                        } else {
                            t.text_muted
                        }),
                )
                .child(badge_pill(scope_tag, false, t, cx)),
        )
        .child(
            div()
                .flex_shrink_0()
                .max_w_full()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_end()
                .gap(px(SC_GAP_COMPACT))
                .when(is_overridden, |d| {
                    let row = Rc::clone(&row);
                    d.child(
                        chip_button("sc-rst", s_ws::reset_btn(loc), false, t).on_click(
                            model_listener(model, move |this, _, w, cx| {
                                if !row.is_current(this) {
                                    return;
                                }
                                if this
                                    .overlays
                                    .recording_shortcut
                                    .as_ref()
                                    .is_some_and(|rec| rec.target_id == row.target_id)
                                {
                                    this.stop_recording_shortcut(w, cx);
                                }
                                let Some(wb) = this
                                    .app
                                    .workbench_mut()
                                    .reset_shortcut_binding(&row.target_id)
                                else {
                                    this.shortcut_save_failed(cx);
                                    return;
                                };
                                this.apply_saved_shortcuts(wb, w, cx);
                            }),
                        ),
                    )
                })
                .children(key_pills)
                .when(row.keys.is_empty(), |d| {
                    d.child(render_record_add_pill(
                        model,
                        "sc-rec",
                        Rc::clone(&row),
                        is_recording_row,
                        is_overridden,
                        loc,
                        fonts.ui.clone(),
                        t,
                    ))
                })
                .when(can_add_more, |d| {
                    if is_recording_add {
                        d.child(render_record_add_pill(
                            model,
                            "sc-add",
                            row,
                            true,
                            true,
                            loc,
                            fonts.ui.clone(),
                            t,
                        ))
                    } else {
                        d.child(
                            div()
                                .id("sc-add")
                                .group("sc-add-btn")
                                .h(t.control_h_sm)
                                .w(t.control_h_sm)
                                .flex_none()
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(t.radius_sm)
                                .cursor_pointer()
                                .bg(t.window_bg)
                                .border_1()
                                .border_color(t.line_strong)
                                .hover(|s| s.bg(t.hover).border_color(t.accent))
                                .active(|s| s.bg(t.selected))
                                .tooltip(tip_in(t, s_ws::add_shortcut_binding_tip(loc), None))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(model_listener(model, move |this, _, w, cx| {
                                    this.toggle_shortcut_recording(
                                        &row,
                                        ShortcutRecordMode::Add,
                                        w,
                                        cx,
                                    );
                                }))
                                .child(
                                    icon(Icon::Plus, IconSize::Sm, t.text_dim, t)
                                        .group_hover("sc-add-btn", |s| s.text_color(t.text)),
                                ),
                        )
                    }
                }),
        )
}

#[cfg(test)]
mod tests {
    use super::{SearchQuery, ShortcutKey, matches_shortcut_filter};

    #[test]
    fn shortcut_row_press_tracks_visible_keys_and_hidden_overrides() {
        use super::{ShortcutRow, keymap::Keymap};
        let target = "seek_forward";
        let capture = |km: &Keymap| ShortcutRow::capture(target.into(), km, &km.bindings());
        let mut km = Keymap::default();
        km.overrides.insert(target.into(), "alt-7".into());
        let down = capture(&km);
        km.overrides.insert("toggle_mute".into(), "alt-4".into());
        assert_eq!(down, capture(&km));
        assert_eq!(down.element_id(), capture(&km).element_id());
        km.overrides.insert(target.into(), "alt-8".into());
        let changed = capture(&km);
        assert_ne!(down, changed);
        assert_ne!(down.element_id(), changed.element_id());
        // A hidden primary must not be cleared by an old Reset either.
        km.overrides.insert("toggle_mute".into(), "alt-8".into());
        let hidden = capture(&km);
        km.overrides.insert(target.into(), String::new());
        let empty = capture(&km);
        assert_eq!(hidden.keys, empty.keys);
        assert_ne!(hidden, empty);
        assert_ne!(hidden.element_id(), empty.element_id());
    }

    #[test]
    fn recorder_never_strips_fn_or_binds_a_repeat_after_release() {
        use super::{
            RecordingShortcut, ShortcutRecordMode, ShortcutRecordOutcome, WorkbenchController,
        };
        let mut wb = WorkbenchController::new(Default::default(), Default::default());
        let rec = RecordingShortcut {
            target_id: "take_screenshot".into(),
            mode: ShortcutRecordMode::Replace(None),
        };
        let event = |spec, is_held| gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse(spec).unwrap(),
            is_held,
            prefer_character_input: false,
        };
        let before = wb.keymap().clone();
        for key in ["fn-ü", "fn-alt-9", "fn", "ctrl", "cmd", "alt", "shift"] {
            assert_eq!(
                rec.record_key(&mut wb, &event(key, false), &Default::default()),
                ShortcutRecordOutcome::Ignored,
            );
        }
        assert_eq!(
            rec.record_key(&mut wb, &event("ü", true), &Default::default()),
            ShortcutRecordOutcome::Ignored,
        );
        assert_eq!(wb.keymap(), &before);
        for key in ["ü", "f15", "alt-shift-left"] {
            assert!(matches!(
                rec.record_key(&mut wb, &event(key, false), &Default::default()),
                ShortcutRecordOutcome::Bound { .. }
            ));
            assert_eq!(wb.keymap().effective_key(&rec.target_id), key);
        }
    }

    #[test]
    fn fixed_entries_are_searchable_and_remain_separate_from_editable_keys() {
        use super::UiLocale::{En, ZhHans};
        let fixed = super::fixed_shortcut_labels(ZhHans, &mut SearchQuery::new(""), true);
        assert_eq!(fixed.len(), 5);
        for key in ["⌘I", "⇧⌘P", "⌘Q", "⌥⇧⌘R", "Esc"] {
            assert!(fixed.iter().any(|label| label.ends_with(key)), "{key}");
        }
        let reset = super::fixed_shortcut_labels(En, &mut SearchQuery::new("appearance"), false);
        assert_eq!(reset, ["Reset appearance  Ctrl+Alt+Shift+R"]);
        assert!(super::fixed_shortcut_labels(En, &mut SearchQuery::new("quit"), false).is_empty());
    }

    #[test]
    fn shortcut_warning_displays_retained_scopes_and_other_keys() {
        use iris_core::keymap::{BindingResult, Keymap, ShortcutRecordMode};
        let mut km = Keymap::default();
        km.import_json(r#"{"scheme":"iris_default","overrides":{},"extra_bindings":{"toggle_pause":["alt-7"]}}"#).unwrap();
        let BindingResult::Conflict(shown) = km.record_binding(
            "frame_forward",
            &ShortcutRecordMode::Replace(Some(".".into())),
            "space",
            true,
            &Default::default(),
        ) else {
            panic!("expected a warning")
        };
        let label = super::s_ws::shortcut_impact(
            super::UiLocale::ZhHans,
            &shown.affected()[0],
            "暂停",
            true,
        );
        for detail in ["暂停", "视频中失效", "音频、文档中保留", "⌥7"] {
            assert!(label.contains(detail), "{label}");
        }
    }

    #[test]
    fn matches_shortcut_filter_matches_titles_keywords_raw_keys_and_display_glyphs() {
        let check = |query: &str, id, title, keywords, binding: &[&str], mac| {
            let keys: Vec<_> = binding
                .iter()
                .map(|raw| ShortcutKey::new(raw, mac))
                .collect();
            matches_shortcut_filter(&mut SearchQuery::new(query), id, title, keywords, &keys)
        };
        for mac in [true, false] {
            for filter in ["command palette", "cmd-p", "mlmb"] {
                assert!(check(
                    filter,
                    "open_palette",
                    "Command Palette",
                    "mlmb minglin",
                    &["cmd-p"],
                    mac
                ));
            }
            assert!(check(
                "截图",
                "screenshot",
                "截取画面",
                "jietu screenshot 截图",
                &["s"],
                mac
            ));
            assert!(!check(
                "截图",
                "fullscreen",
                "全屏",
                "quanping",
                &["f"],
                mac
            ));
            assert!(check("←", "seek_back", "后退", "seek", &["left"], mac));
            for filter in ["d", "→", "→ d"] {
                assert!(check(
                    filter,
                    "seek_forward",
                    "前进",
                    "seek",
                    &["right", "d"],
                    mac
                ));
            }
            let shift = if mac { "⇧f" } else { "shift+f" };
            assert!(check(shift, "custom_act", "Custom", "", &["F"], mac));
            let umlaut = if mac { "⌘ö" } else { "ö" };
            assert!(check(
                umlaut,
                "custom_umlaut",
                "Custom",
                "",
                &["cmd-ö"],
                mac
            ));
        }
        assert!(check(
            "⌘p",
            "open_palette",
            "命令面板",
            "mlmb",
            &["cmd-p"],
            true
        ));
        assert!(check(
            "ctrl+alt+shift+win+backspace",
            "custom_act",
            "Custom",
            "",
            &["ctrl-alt-shift-cmd-backspace"],
            false
        ));
    }
}
