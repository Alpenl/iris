//! Interactive keyboard shortcut settings tab: 4 `KeymapScheme` switcher,
//! keystroke recorder interceptor, scope conflict alerts, and rebindable rows.

use std::collections::BTreeSet;

use gpui::{
    AnyElement, App, ClipboardItem, Context, Div, Entity, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, ParentElement, Rgba, SharedString, StatefulInteractiveElement,
    Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_app::{AppModel, ShortcutRecordMode, ShortcutRecordOutcome};
use iris_core::keymap::{self, ConflictTarget, KeymapScheme, ShortcutConflict};
use iris_core::locale::UiLocale;

use super::super::WindowShell;
use super::super::kit::form::{chip_button, segmented};
use super::super::kit::text_field::{TextFieldKind, TextFieldSpec, render_text_field};
use super::super::kit::{
    ButtonSize, IconSize, badge_pill, ellipsis_text, hstack, icon, icon_px, section_label,
    stable_element_id, tip_in, vstack,
};
use super::super::state::{
    RESET_ALL_SHORTCUTS, RecordingShortcut, SettingsTab, ShortcutFilter, settings_keys,
};
use super::super::strings::presets as p_str;
use super::super::strings::settings::{self as s_str, workspace as s_ws};
use super::super::views::model_listener;
use super::confirm_button;
use crate::assets::Icon;
use crate::platform::IS_MACOS;
use crate::theme::{ThemeFonts, ThemeTokens};

pub(in crate::ui) fn scope_short_label(entry: &keymap::ActionEntry, loc: UiLocale) -> &'static str {
    s_ws::shortcut_scope_label(loc, entry.scope_mask(), entry.context.contains("Viewport"))
}

impl WindowShell {
    fn inactive_shortcut_targets(&self) -> BTreeSet<String> {
        self.keymap()
            .dynamic_targets()
            .filter(|id| !self.shortcut_target_available(id))
            .map(str::to_owned)
            .collect()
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
        self.text_inputs.clear_form_key_here(window);
        self.stop_recording_shortcut(window, cx);
        self.overlays.reset_settings_scroll();
        self.notify_ui(cx);
    }

    fn toggle_shortcut_recording(
        &mut self,
        target_id: String,
        mode: ShortcutRecordMode,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_settings_window(w)
            || self.overlays.dialog_in_settings
            || self.has_trusted_modal()
            || self.overlays.settings_tab != SettingsTab::Shortcuts
            || !self.shortcut_target_available(&target_id)
        {
            return;
        }
        let next = RecordingShortcut { target_id, mode };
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
        let Some(rec) = self.overlays.recording_shortcut.clone() else {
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
        let mods = ev.keystroke.modifiers;
        match self.app.workbench_mut().record_shortcut_keystroke(
            &rec.target_id,
            &rec.mode,
            ev.keystroke.key.as_str(),
            mods.platform,
            mods.control,
            mods.alt,
            mods.shift,
            IS_MACOS,
            &inactive,
        ) {
            ShortcutRecordOutcome::Ignored => {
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
                self.apply_workbench_changes(changes, Some(w), cx);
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
        this.apply_workbench_changes(wb, Some(w), cx);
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
        .child(
            div()
                .flex_none()
                .text_size(t.text_md)
                .text_color(t.text)
                .child(s_ws::shortcuts_heading(loc)),
        )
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
                                    this.apply_workbench_changes(wb, Some(w), cx);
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
            this.apply_workbench_changes(wb, Some(w), cx);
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
    let rec_id = rec.target_id;
    let replace_key = match rec.mode {
        ShortcutRecordMode::Replace(old_key) => Some(old_key),
        ShortcutRecordMode::Add => None,
    };

    let cancel = chip_button("cancel-rec-banner", s_str::cancel_label(loc), false, t);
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
                .when_some(replace_key, |d, old_key| {
                    d.child(
                        chip_button("unbind-rec-banner", s_ws::unbind_btn(loc), false, t).on_click(
                            model_listener(model, move |this, _, w, cx| {
                                this.stop_recording_shortcut(w, cx);
                                this.overlays.shortcut_conflict = None;
                                let wb = match old_key.as_deref() {
                                    Some(key) => this
                                        .app
                                        .workbench_mut()
                                        .remove_shortcut_binding(&rec_id, key),
                                    None => this.app.workbench_mut().unbind_shortcut(&rec_id),
                                };
                                let Some(wb) = wb else {
                                    this.shortcut_save_failed(cx);
                                    return;
                                };
                                this.apply_workbench_changes(wb, Some(w), cx);
                                let cur = this.ui_locale();
                                this.show_toast(s_ws::unbound_shortcut_toast(cur), cx);
                            }),
                        ),
                    )
                })
                .child(cancel.on_click(model_listener(model, |this, _, w, cx| {
                    this.overlays.shortcut_conflict = None;
                    this.stop_recording_shortcut(w, cx);
                    this.notify_ui(cx);
                }))),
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
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(t.text_sm)
                        .text_color(t.text)
                        .child(s_ws::shortcut_impact(loc, item, &name, IS_MACOS)),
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
                .child(div().text_size(t.text_sm).text_color(t.danger).child(title))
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
                                    this.apply_workbench_changes(changes, Some(w), cx);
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

#[inline]
fn keystroke_display_differs_from_raw(raw: &str) -> bool {
    // Single lowercase/digit/punctuation ASCII keys ("f", "m", "[", "0") and literal-case
    // key names ("space", "tab", "home", "end", "esc") format to the exact same ASCII text
    // modulo case, which `effective_key` already matched case-insensitively.
    // Single uppercase ASCII letters ("F") gain an implicit `shift-` prefix ("⇧F" / "Shift+F")
    // under `canonical_binding`, so they DO differ from raw.
    let single_unshifted_ascii = raw.len() == 1
        && raw.as_bytes()[0].is_ascii_graphic()
        && !raw.as_bytes()[0].is_ascii_uppercase();
    !single_unshifted_ascii && !matches!(raw, "space" | "tab" | "home" | "end" | "esc")
}

#[inline]
fn token_can_appear_in_keystroke_display(tok: &str, effective_key: &str) -> bool {
    if tok.len() > effective_key.len().saturating_add(24) {
        return false;
    }
    if !effective_key.is_ascii() {
        return true;
    }
    tok.chars().all(|c| {
        c.is_ascii()
            || matches!(
                c,
                '⌃' | '⌥' | '⇧' | '⌘' | '←' | '→' | '↑' | '↓' | '↩' | '⌫' | '⌦'
            )
    })
}

fn matches_shortcut_filter(
    tokens: &[String],
    target_id: &str,
    title: &str,
    keywords: &str,
    effective_keys: &[String],
) -> bool {
    if tokens.is_empty() {
        return true;
    }
    let base = [title, target_id, keywords];
    let mut displays: Vec<Option<String>> = vec![None; effective_keys.len()];
    tokens.iter().all(|tok| {
        if base
            .iter()
            .any(|field| super::super::contains_lowercased_needle(field, tok))
        {
            return true;
        }
        for (idx, key) in effective_keys.iter().enumerate() {
            if super::super::contains_lowercased_needle(key, tok) {
                return true;
            }
            if !key.is_empty()
                && keystroke_display_differs_from_raw(key)
                && token_can_appear_in_keystroke_display(tok, key)
            {
                let disp = displays[idx]
                    .get_or_insert_with(|| keymap::format_keystroke_display(key, IS_MACOS));
                if super::super::contains_lowercased_needle(disp, tok) {
                    return true;
                }
            }
        }
        false
    })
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

struct ShortcutFilterCounts {
    modified: usize,
    has_presets: bool,
    has_plugins: bool,
}

fn filter_custom_shortcut_rows(
    rows: Vec<(String, String)>,
    live: &keymap::Keymap,
    cur_filter: ShortcutFilter,
    skip_filter: ShortcutFilter,
    filter_tokens: &[String],
    keywords: &str,
) -> Vec<(String, String)> {
    if matches!(cur_filter, ShortcutFilter::Category(_)) || cur_filter == skip_filter {
        return Vec::new();
    }
    rows.into_iter()
        .filter(|(id, title)| {
            let keys = live.effective_keys(id);
            (cur_filter != ShortcutFilter::Modified || live.is_overridden(id))
                && matches_shortcut_filter(filter_tokens, id, title, keywords, &keys)
        })
        .collect()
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

struct CategoryFilterCtx<'a> {
    cur_filter: ShortcutFilter,
    filter_tokens: &'a [String],
    recording: Option<&'a RecordingShortcut>,
    live: &'a keymap::Keymap,
    loc: UiLocale,
}

fn build_category_sections(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    all_groups: &[(keymap::ActionCategory, Vec<&'static keymap::ActionEntry>)],
    fctx: &CategoryFilterCtx<'_>,
    t: ThemeTokens,
    cx: &App,
) -> Vec<gpui::Div> {
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let mut first_row = true;
    all_groups
        .iter()
        .filter_map(|(cat, entries)| {
            if matches!(
                fctx.cur_filter,
                ShortcutFilter::Plugins | ShortcutFilter::Presets
            ) || matches!(fctx.cur_filter, ShortcutFilter::Category(c) if c != *cat)
            {
                return None;
            }
            let filtered: Vec<_> = entries
                .iter()
                .copied()
                .filter(|entry| {
                    if fctx.cur_filter == ShortcutFilter::Modified
                        && !m.keymap().is_overridden(entry.id)
                    {
                        return false;
                    }
                    let title = super::super::strings::actions::action_title(fctx.loc, entry.id);
                    let kw = super::super::strings::actions::action_search_keywords(entry.id);
                    let eff = fctx.live.effective_keys(entry.id);
                    matches_shortcut_filter(fctx.filter_tokens, entry.id, title, kw, &eff)
                })
                .collect();
            if filtered.is_empty() {
                return None;
            }
            Some(
                rows_section(
                    super::super::strings::actions::action_category_label(fctx.loc, *cat),
                    t,
                )
                .children(filtered.into_iter().map(|entry| {
                    render_shortcut_recorder_row(
                        model,
                        m,
                        ShortcutRowSpec {
                            target_id: entry.id.to_owned(),
                            title: super::super::strings::actions::action_title(fctx.loc, entry.id)
                                .to_owned(),
                            scope_tag: Some(scope_short_label(entry, fctx.loc)),
                            active_recording: fctx.recording,
                            live: fctx.live,
                            #[cfg(any(debug_assertions, feature = "devtools"))]
                            probe_primary: std::mem::take(&mut first_row),
                        },
                        t,
                        cx,
                    )
                })),
            )
        })
        .collect()
}

fn fixed_shortcut_labels(loc: UiLocale, filter_tokens: &[String], is_macos: bool) -> Vec<String> {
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
            matches_shortcut_filter(
                filter_tokens,
                id,
                title,
                keywords,
                &[key.to_owned(), display.clone()],
            )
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
    let live = m.live_keymap();
    let cur_scheme = m.keymap().scheme;
    let has_any_overrides = m.keymap().has_overrides();
    let confirm_reset_all = m.is_confirming(RESET_ALL_SHORTCUTS);
    let cur_filter = m.overlays.shortcut_filter;
    let recording = m.overlays.recording_shortcut.clone();
    let filter_raw = m
        .form_value(settings_keys::SHORTCUT_FILTER)
        .trim()
        .to_string();
    let filter_tokens: Vec<String> = filter_raw
        .split_whitespace()
        .map(str::to_lowercase)
        .filter(|s| !s.is_empty())
        .collect();

    let all_groups = grouped_actions();
    let all_preset_rows: Vec<(String, String)> = m
        .app
        .all_presets()
        .into_iter()
        .map(|p| {
            let title = p_str::preset_display_name(loc, &p);
            (format!("preset:{}", p.id), title)
        })
        .filter(|(id, _)| m.shortcut_target_available(id))
        .collect();
    let has_presets = !all_preset_rows.is_empty();
    let all_plugin_rows: Vec<(String, String)> = m
        .plugins()
        .window()
        .commands()
        .into_iter()
        .map(|(pid, pname, spec)| {
            (
                format!("plugin:{pid}:{}", spec.id),
                format!("{pname} · {}", spec.title),
            )
        })
        .filter(|(id, _)| m.shortcut_target_available(id))
        .collect();
    let has_plugins = !all_plugin_rows.is_empty();
    let modified_count = all_groups
        .iter()
        .flat_map(|(_, entries)| entries.iter())
        .filter(|entry| m.keymap().is_overridden(entry.id))
        .count()
        + all_preset_rows
            .iter()
            .filter(|(id, _)| m.keymap().is_overridden(id))
            .count()
        + all_plugin_rows
            .iter()
            .filter(|(id, _)| m.keymap().is_overridden(id))
            .count();

    let preset_rows = filter_custom_shortcut_rows(
        all_preset_rows,
        &live,
        cur_filter,
        ShortcutFilter::Plugins,
        &filter_tokens,
        p_str::PRESET_SHORTCUT_KEYWORDS,
    );
    let plugin_rows = filter_custom_shortcut_rows(
        all_plugin_rows,
        &live,
        cur_filter,
        ShortcutFilter::Presets,
        &filter_tokens,
        s_ws::PLUGIN_SHORTCUT_KEYWORDS,
    );

    let rec_ref = recording.as_ref();
    let live = live.as_ref();
    let custom_row = |badge: &'static str| {
        move |(target_id, title): (String, String)| {
            render_shortcut_recorder_row(
                model,
                m,
                ShortcutRowSpec {
                    target_id,
                    title,
                    scope_tag: Some(badge),
                    active_recording: rec_ref,
                    live,
                    #[cfg(any(debug_assertions, feature = "devtools"))]
                    probe_primary: false,
                },
                t,
                cx,
            )
        }
    };

    let filter_chips = render_shortcut_filter_chips(
        model,
        all_groups,
        cur_filter,
        ShortcutFilterCounts {
            modified: modified_count,
            has_presets,
            has_plugins,
        },
        loc,
        t,
    );
    let category_sections = build_category_sections(
        model,
        m,
        all_groups,
        &CategoryFilterCtx {
            cur_filter,
            filter_tokens: &filter_tokens,
            recording: rec_ref,
            live,
            loc,
        },
        t,
        cx,
    );
    let fixed = if cur_filter == ShortcutFilter::All {
        fixed_shortcut_labels(loc, &filter_tokens, IS_MACOS)
    } else {
        Vec::new()
    };
    let no_matches = fixed.is_empty()
        && category_sections.is_empty()
        && preset_rows.is_empty()
        && plugin_rows.is_empty();
    let filter_bar = render_shortcut_filter_bar(model, &filter_raw, loc, window, t, cx);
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
                    hstack(10.)
                        .w_full()
                        .flex_wrap()
                        .gap_y(px(4.))
                        .children(fixed.into_iter().map(|label| {
                            div()
                                .text_size(t.text_sm)
                                .text_color(t.text_muted)
                                .child(label)
                        })),
                ),
            )
        })
        .children(category_sections)
        .when(!preset_rows.is_empty(), |d| {
            d.child(
                rows_section(p_str::preset_shortcuts_section(loc), t)
                    .pt(px(crate::theme::SPACE_XS))
                    .children(
                        preset_rows
                            .into_iter()
                            .map(custom_row(p_str::preset_shortcut_badge(loc))),
                    ),
            )
        })
        .when(!plugin_rows.is_empty(), |d| {
            d.child(
                rows_section(s_ws::plugin_shortcuts_section(loc), t)
                    .pt(px(crate::theme::SPACE_XS))
                    .children(
                        plugin_rows
                            .into_iter()
                            .map(custom_row(s_ws::plugin_badge(loc))),
                    ),
            )
        })
}

struct ShortcutRowSpec<'a> {
    target_id: String,
    title: String,
    scope_tag: Option<&'static str>,
    active_recording: Option<&'a RecordingShortcut>,
    live: &'a keymap::Keymap,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    probe_primary: bool,
}

#[allow(clippy::too_many_arguments)]
fn render_record_add_pill(
    model: &Entity<WindowShell>,
    btn_id: SharedString,
    target_id: String,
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
            this.toggle_shortcut_recording(target_id.clone(), ShortcutRecordMode::Add, w, cx);
        }))
        .child(label)
}

struct KeyPillSpec<'a> {
    target_id: &'a str,
    slot_idx: usize,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    probe: bool,
    raw_key: String,
    is_recording_slot: bool,
    is_overridden: bool,
    loc: UiLocale,
}

fn render_shortcut_key_pill(
    model: &Entity<WindowShell>,
    spec: KeyPillSpec<'_>,
    fonts: &ThemeFonts,
    t: ThemeTokens,
) -> Div {
    let KeyPillSpec {
        target_id,
        slot_idx,
        #[cfg(any(debug_assertions, feature = "devtools"))]
        probe,
        raw_key,
        is_recording_slot,
        is_overridden,
        loc,
    } = spec;
    let key_text = if is_recording_slot {
        s_ws::press_combo_placeholder(loc).to_string()
    } else {
        let formatted = keymap::format_keystroke_display(&raw_key, IS_MACOS);
        if formatted.is_empty() {
            raw_key.clone()
        } else {
            formatted
        }
    };

    let key_btn_id = SharedString::from(format!("sc-key:{target_id}:{slot_idx}"));
    let rm_btn_id = SharedString::from(format!("sc-rm:{target_id}:{slot_idx}"));
    let id_rebind = target_id.to_owned();
    let key_rebind = raw_key.clone();
    let id_rm = target_id.to_owned();
    let key_rm = raw_key;
    let close_size = (t.icon_sm - px(2.)).max(px(10.));
    let rm_w = px((f32::from(t.control_h_sm) - 2.).max(20.));

    let bind_key = div().id(key_btn_id);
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
                        id_rebind.clone(),
                        ShortcutRecordMode::Replace(Some(key_rebind.clone())),
                        w,
                        cx,
                    );
                }))
                .child(key_text),
        )
        .child(
            div()
                .id(rm_btn_id)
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
                    if this
                        .overlays
                        .recording_shortcut
                        .as_ref()
                        .is_some_and(|rec| rec.target_id == id_rm)
                    {
                        this.stop_recording_shortcut(w, cx);
                    }
                    if this
                        .overlays
                        .shortcut_conflict
                        .as_ref()
                        .is_some_and(|c| c.target_id() == id_rm)
                    {
                        this.overlays.shortcut_conflict = None;
                    }
                    let Some(wb) = this
                        .app
                        .workbench_mut()
                        .remove_shortcut_binding(&id_rm, &key_rm)
                    else {
                        this.shortcut_save_failed(cx);
                        return;
                    };
                    this.apply_workbench_changes(wb, Some(w), cx);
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
        target_id,
        title,
        scope_tag,
        active_recording,
        live,
        #[cfg(any(debug_assertions, feature = "devtools"))]
        probe_primary,
    } = spec;
    let loc = m.ui_locale();
    let fonts = ThemeFonts::of(cx);
    let is_recording_row = active_recording.is_some_and(|rec| rec.target_id == target_id);
    let is_recording_add = active_recording
        .is_some_and(|rec| rec.target_id == target_id && rec.mode == ShortcutRecordMode::Add);
    let is_overridden = m.keymap().is_overridden(&target_id);
    let effective_keys = live.effective_keys(&target_id);
    let can_add_more =
        !effective_keys.is_empty() && effective_keys.len() < keymap::MAX_BINDINGS_PER_ACTION;

    let id_reset = target_id.clone();
    let reset_btn_id = SharedString::from(format!("sc-rst:{target_id}"));
    let id_add = target_id.clone();
    let add_btn_id = SharedString::from(format!("sc-add:{target_id}"));
    let id_unbound = target_id.clone();
    let unbound_btn_id = SharedString::from(format!("sc-rec:{target_id}"));

    let key_pills: Vec<Div> = effective_keys
        .iter()
        .enumerate()
        .map(|(slot_idx, raw_key)| {
            let is_recording_slot = active_recording.is_some_and(|rec| {
                rec.target_id == target_id
                    && rec.mode == ShortcutRecordMode::Replace(Some(raw_key.clone()))
            });
            render_shortcut_key_pill(
                model,
                KeyPillSpec {
                    target_id: &target_id,
                    slot_idx,
                    #[cfg(any(debug_assertions, feature = "devtools"))]
                    probe: probe_primary && slot_idx == 0,
                    raw_key: raw_key.clone(),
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
                .when_some(scope_tag, |d, tag| d.child(badge_pill(tag, false, t, cx))),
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
                    d.child(
                        chip_button(reset_btn_id, s_ws::reset_btn(loc), false, t).on_click(
                            model_listener(model, move |this, _, w, cx| {
                                if this
                                    .overlays
                                    .recording_shortcut
                                    .as_ref()
                                    .is_some_and(|rec| rec.target_id == id_reset)
                                {
                                    this.stop_recording_shortcut(w, cx);
                                }
                                let Some(wb) =
                                    this.app.workbench_mut().reset_shortcut_binding(&id_reset)
                                else {
                                    this.shortcut_save_failed(cx);
                                    return;
                                };
                                this.apply_workbench_changes(wb, Some(w), cx);
                            }),
                        ),
                    )
                })
                .children(key_pills)
                .when(effective_keys.is_empty(), |d| {
                    d.child(render_record_add_pill(
                        model,
                        unbound_btn_id,
                        id_unbound,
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
                            add_btn_id,
                            id_add,
                            true,
                            true,
                            loc,
                            fonts.ui.clone(),
                            t,
                        ))
                    } else {
                        d.child(
                            div()
                                .id(add_btn_id)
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
                                        id_add.clone(),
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
    use super::matches_shortcut_filter;

    #[test]
    fn fixed_entries_are_searchable_and_remain_separate_from_editable_keys() {
        use super::UiLocale::{En, ZhHans};
        let fixed = super::fixed_shortcut_labels(ZhHans, &[], true);
        assert_eq!(fixed.len(), 5);
        for key in ["⌘I", "⇧⌘P", "⌘Q", "⌥⇧⌘R", "Esc"] {
            assert!(fixed.iter().any(|label| label.ends_with(key)), "{key}");
        }
        let reset = super::fixed_shortcut_labels(En, &["appearance".into()], false);
        assert_eq!(reset, ["Reset appearance  Ctrl+Alt+Shift+R"]);
        assert!(super::fixed_shortcut_labels(En, &["quit".into()], false).is_empty());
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
        let toks =
            |q: &str| -> Vec<String> { q.split_whitespace().map(str::to_lowercase).collect() };
        let keys = |xs: &[&str]| -> Vec<String> { xs.iter().map(|s| (*s).to_owned()).collect() };
        assert!(matches_shortcut_filter(
            &toks("command palette"),
            "open_palette",
            "Command Palette",
            "mlmb minglin",
            &keys(&["cmd-p"]),
        ));
        assert!(matches_shortcut_filter(
            &toks("cmd-p"),
            "open_palette",
            "命令面板",
            "mlmb",
            &keys(&["cmd-p"]),
        ));
        if crate::platform::IS_MACOS {
            assert!(matches_shortcut_filter(
                &toks("⌘p"),
                "open_palette",
                "命令面板",
                "mlmb",
                &keys(&["cmd-p"]),
            ));
            assert!(matches_shortcut_filter(
                &toks("←"),
                "seek_back",
                "后退",
                "seek",
                &keys(&["left"]),
            ));
        }
        assert!(matches_shortcut_filter(
            &toks("截图"),
            "screenshot",
            "截取画面",
            "jietu screenshot 截图",
            &keys(&["s"]),
        ));
        assert!(!matches_shortcut_filter(
            &toks("截图"),
            "fullscreen",
            "全屏",
            "quanping",
            &keys(&["f"]),
        ));
        // Secondary multi-bindings also participate in filter matching (raw & formatted).
        assert!(matches_shortcut_filter(
            &toks("d"),
            "seek_forward",
            "前进",
            "seek",
            &keys(&["right", "d"]),
        ));
        assert!(matches_shortcut_filter(
            &toks("→"),
            "seek_forward",
            "前进",
            "seek",
            &keys(&["right", "d"]),
        ));
        // Uppercase single ASCII key ("F") has implicit shift ("⇧F" / "Shift+F").
        assert!(super::keystroke_display_differs_from_raw("F"));
        let shifted_query = if crate::platform::IS_MACOS {
            "⇧f"
        } else {
            "shift+f"
        };
        assert!(matches_shortcut_filter(
            &toks(shifted_query),
            "custom_act",
            "Custom",
            "",
            &keys(&["F"]),
        ));
        // Long 4-modifier Windows chords (>24 bytes) and non-ASCII keys ("cmd-ö") stay allowed.
        assert!(super::token_can_appear_in_keystroke_display(
            "ctrl+alt+shift+win+backspace",
            "ctrl-alt-shift-cmd-backspace",
        ));
        let non_ascii_query = if crate::platform::IS_MACOS {
            "⌘ö"
        } else {
            "ö"
        };
        assert!(matches_shortcut_filter(
            &toks(non_ascii_query),
            "custom_umlaut",
            "Custom",
            "",
            &keys(&["cmd-ö"]),
        ));
    }
}
