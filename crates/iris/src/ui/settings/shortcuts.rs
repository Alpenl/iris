//! Interactive keyboard shortcut settings tab: 4 `KeymapScheme` switcher,
//! keystroke recorder interceptor, scope conflict alerts, and rebindable rows.

use gpui::{
    AnyElement, App, ClipboardItem, Context, Div, Entity, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, ParentElement, Rgba, SharedString, StatefulInteractiveElement,
    Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_app::ShortcutRecordOutcome;
use iris_core::keymap::{self, ConflictTarget, KeymapScheme};
use iris_core::locale::UiLocale;

use super::super::WindowShell;
use super::super::kit::form::{chip_button, segmented};
use super::super::kit::text_field::{TextFieldKind, TextFieldSpec, render_text_field};
use super::super::kit::{
    Button, ButtonSize, ButtonVariant, badge_pill, ellipsis_text, hstack, section_label, vstack,
};
use super::super::state::{SettingsTab, ShortcutConflictInfo, ShortcutFilter, settings_keys};
use super::super::strings::presets as p_str;
use super::super::strings::settings::{self as s_str, workspace as s_ws};
use super::super::views::model_listener;
use crate::assets::Icon;
use crate::platform::IS_MACOS;
use crate::theme::{ThemeFonts, ThemeTokens};

fn scope_short_label(entry: &keymap::ActionEntry, loc: UiLocale) -> &'static str {
    let ctxs = entry.gpui_contexts(entry.default_key);
    let has_v = ctxs.iter().any(|c| c.contains("video"));
    let has_a = ctxs.iter().any(|c| c.contains("audio"));
    let has_i = ctxs.iter().any(|c| c.contains("image"));
    s_ws::shortcut_scope_label(loc, has_v, has_a, has_i, entry.context.contains("Viewport"))
}

impl WindowShell {
    fn shortcut_save_failed(&mut self, cx: &mut Context<Self>) {
        self.show_toast(s_ws::shortcut_save_failed(self.ui_locale()), cx);
    }

    fn stop_recording_shortcut(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overlays.recording_shortcut = None;
        self.reconcile_input_focus(window, cx);
    }

    fn select_shortcut_filter(
        &mut self,
        filter: ShortcutFilter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.overlays.shortcut_filter = filter;
        self.text_inputs.active_form_key = None;
        self.stop_recording_shortcut(window, cx);
        self.overlays.reset_settings_scroll();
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
        let Some((target_id, ctx_pred)) = self.overlays.recording_shortcut.clone() else {
            return;
        };
        let mods = ev.keystroke.modifiers;
        match self.app.workbench_mut().record_shortcut_keystroke(
            &target_id,
            &ctx_pred,
            ev.keystroke.key.as_str(),
            mods.platform,
            mods.control,
            mods.alt,
            mods.shift,
            IS_MACOS,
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
            ShortcutRecordOutcome::Conflict {
                display,
                canonical,
                target,
            } => {
                let loc = self.ui_locale();
                let other = super::super::strings::actions::describe_conflict(loc, &target);
                let warn = s_ws::shortcut_conflict_msg(loc, &display, &other);
                self.overlays.shortcut_conflict = Some(ShortcutConflictInfo {
                    message: warn.clone(),
                    target_id,
                    context_pred: ctx_pred,
                    canonical,
                    display,
                    conflict_target: target,
                });
                self.notify_ui(cx);
                self.show_error_toast(warn, cx);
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

/// Human label for the target currently being recorded.
fn recording_label(m: &WindowShell, rec: &str) -> String {
    let loc = m.ui_locale();
    if keymap::find_action(rec).is_some() {
        super::super::strings::actions::action_title(loc, rec).to_string()
    } else if let Some(preset_id) = rec.strip_prefix("preset:") {
        m.app
            .find_preset(preset_id)
            .map(|p| p_str::preset_display_name(loc, &p))
            .unwrap_or_else(|| rec.to_owned())
    } else if let Some(rest) = rec.strip_prefix("plugin:") {
        m.plugins()
            .commands()
            .into_iter()
            .find(|(pid, _, spec)| {
                rest.strip_prefix(*pid)
                    .and_then(|tail| tail.strip_prefix(':'))
                    == Some(spec.id.as_str())
            })
            .map(|(_, pname, spec)| format!("{pname} · {}", spec.title))
            .unwrap_or_else(|| rec.to_owned())
    } else {
        rec.to_owned()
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
    loc: UiLocale,
    t: ThemeTokens,
) -> impl IntoElement {
    let reset_enabled = has_any_overrides || confirm_reset_all;
    let (label, variant) = if confirm_reset_all {
        (s_str::confirm_again(loc), ButtonVariant::Danger)
    } else {
        (s_ws::reset_all_shortcuts_btn(loc), ButtonVariant::Secondary)
    };
    let reset_all_btn = Button::text("reset-all-shortcuts", label, variant, ButtonSize::Sm, t)
        .disabled_with_tip(
            !reset_enabled,
            s_ws::shortcuts_already_default(loc),
            crate::ui::kit::tip_in(t, label, None),
        )
        .on_click(model_listener(model, |this, _, w, cx| {
            if this.keymap().overrides.is_empty() && !this.is_confirming("reset-all-shortcuts") {
                return;
            }
            if !this.confirm_destructive("reset-all-shortcuts", cx) {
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
    rec_id: String,
    rec_label: String,
    loc: UiLocale,
    t: ThemeTokens,
) -> impl IntoElement {
    banner(t.accent, t.selected, t)
        .child(
            div()
                .flex_1()
                .min_w(px(160.))
                .text_size(t.text_sm)
                .text_color(t.text)
                .child(s_ws::recording_banner_text(loc, &rec_label)),
        )
        .child(
            hstack(6.)
                .flex_shrink_0()
                .max_w_full()
                .flex_wrap()
                .child(
                    chip_button("unbind-rec-banner", s_ws::unbind_btn(loc), false, t).on_click(
                        model_listener(model, move |this, _, w, cx| {
                            this.stop_recording_shortcut(w, cx);
                            this.overlays.shortcut_conflict = None;
                            let Some(wb) = this.app.workbench_mut().unbind_shortcut(&rec_id) else {
                                this.shortcut_save_failed(cx);
                                return;
                            };
                            this.apply_workbench_changes(wb, Some(w), cx);
                            let cur = this.ui_locale();
                            this.show_toast(s_ws::unbound_shortcut_toast(cur), cx);
                        }),
                    ),
                )
                .child(
                    chip_button("cancel-rec-banner", s_str::cancel_label(loc), false, t).on_click(
                        model_listener(model, |this, _, w, cx| {
                            this.stop_recording_shortcut(w, cx);
                            this.notify_ui(cx);
                        }),
                    ),
                ),
        )
}

fn conflict_banner(
    model: &Entity<WindowShell>,
    conflict: ShortcutConflictInfo,
    loc: UiLocale,
    t: ThemeTokens,
) -> impl IntoElement {
    let is_reserved = matches!(conflict.conflict_target, ConflictTarget::Reserved(_));
    let target_for_override = conflict.target_id.clone();
    let ctx_for_override = conflict.context_pred.clone();
    let canon_for_override = conflict.canonical.clone();
    let disp_for_override = conflict.display.clone();
    let conflict_target_locate = conflict.conflict_target.clone();

    banner(t.danger, t.window_bg, t)
        .child(
            div()
                .flex_1()
                .min_w(px(160.))
                .text_size(t.text_sm)
                .text_color(t.danger)
                .child(conflict.message),
        )
        .child(
            hstack(6.)
                .flex_shrink_0()
                .max_w_full()
                .flex_wrap()
                .when(!is_reserved, |d| {
                    d.child(
                        chip_button(
                            "override-conflict-banner",
                            s_ws::override_conflict_btn(loc),
                            true,
                            t,
                        )
                        .on_click(model_listener(
                            model,
                            move |this, _, w, cx| {
                                if let Some(wb) = this.app.workbench_mut().force_override_shortcut(
                                    &target_for_override,
                                    &ctx_for_override,
                                    &canon_for_override,
                                ) {
                                    this.stop_recording_shortcut(w, cx);
                                    this.overlays.shortcut_conflict = None;
                                    this.apply_workbench_changes(wb, Some(w), cx);
                                    let cur = this.ui_locale();
                                    this.show_toast(
                                        s_ws::overrode_shortcut_toast(cur, &disp_for_override),
                                        cx,
                                    );
                                } else {
                                    this.shortcut_save_failed(cx);
                                }
                            },
                        )),
                    )
                    .child(
                        chip_button(
                            "locate-conflict-banner",
                            s_ws::locate_conflict_btn(loc),
                            false,
                            t,
                        )
                        .on_click(model_listener(
                            model,
                            move |this, _, w, cx| {
                                let cur = this.ui_locale();
                                let needle = match &conflict_target_locate {
                                    ConflictTarget::Action(id) => {
                                        super::super::strings::actions::action_title(cur, id)
                                            .to_string()
                                    }
                                    ConflictTarget::Plugin(pref) => pref.clone(),
                                    ConflictTarget::Preset(pid) => this
                                        .app
                                        .find_preset(pid)
                                        .map(|p| p_str::preset_display_name(cur, &p))
                                        .unwrap_or_else(|| pid.clone()),
                                    ConflictTarget::Other(other) => other.clone(),
                                    ConflictTarget::Reserved(_) => String::new(),
                                };
                                if !needle.is_empty() {
                                    this.stop_recording_shortcut(w, cx);
                                    this.overlays.shortcut_filter = ShortcutFilter::All;
                                    this.overlays.reset_settings_scroll();
                                    this.set_form_value(settings_keys::SHORTCUT_FILTER, needle);
                                    this.notify_ui(cx);
                                }
                            },
                        )),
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
    effective_key: &str,
) -> bool {
    if tokens.is_empty() {
        return true;
    }
    let base = [title, target_id, keywords, effective_key];
    let can_format_display =
        !effective_key.is_empty() && keystroke_display_differs_from_raw(effective_key);
    let mut display: Option<String> = None;
    tokens.iter().all(|tok| {
        if base
            .iter()
            .any(|field| super::super::contains_lowercased_needle(field, tok))
        {
            return true;
        }
        if !can_format_display || !token_can_appear_in_keystroke_display(tok, effective_key) {
            return false;
        }
        let disp = display
            .get_or_insert_with(|| keymap::format_keystroke_display(effective_key, IS_MACOS));
        super::super::contains_lowercased_needle(disp, tok)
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
    let recording_id = m
        .overlays
        .recording_shortcut
        .as_ref()
        .map(|(id, _)| id.clone());
    let conflict_info = m.overlays.shortcut_conflict.clone();
    if recording_id.is_none() && conflict_info.is_none() {
        return None;
    }
    let rec_banner = recording_id.map(|rec| {
        let label = recording_label(m, &rec);
        recording_banner(model, rec, label, loc, t)
    });
    Some(
        vstack(8.)
            .w_full()
            .when_some(rec_banner, |d, b| d.child(b))
            .when_some(conflict_info, |d, info| {
                d.child(conflict_banner(model, info, loc, t))
            })
            .into_any_element(),
    )
}

const SC_GAP_ROW: f32 = 10.;
const SC_GAP_COMPACT: f32 = 6.;
const SC_PAD_TIGHT: f32 = 2.;
const SC_LABEL_MIN_W: f32 = 140.;
const SC_KEY_BTN_MIN_W: f32 = 68.;

struct ShortcutFilterCounts {
    modified: usize,
    has_presets: bool,
    has_plugins: bool,
}

fn filter_custom_shortcut_rows(
    rows: Vec<(String, String)>,
    m: &WindowShell,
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
            (cur_filter != ShortcutFilter::Modified || m.keymap().is_overridden(id))
                && matches_shortcut_filter(
                    filter_tokens,
                    id,
                    title,
                    keywords,
                    &m.keymap().effective_key(id),
                )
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
    hstack(4.)
        .w_full()
        .flex_wrap()
        .gap_y(px(crate::theme::SPACE_XS))
        .child(
            chip_button(
                "sc-filter-all",
                s_ws::shortcut_filter_all(loc),
                cur_filter == ShortcutFilter::All,
                t,
            )
            .on_click(model_listener(model, |this, _, w, cx| {
                this.select_shortcut_filter(ShortcutFilter::All, w, cx);
            })),
        )
        .child(
            chip_button(
                "sc-filter-modified",
                s_ws::shortcut_filter_modified(loc, counts.modified),
                cur_filter == ShortcutFilter::Modified,
                t,
            )
            .on_click(model_listener(model, |this, _, w, cx| {
                this.select_shortcut_filter(ShortcutFilter::Modified, w, cx);
            })),
        )
        .children(all_groups.iter().enumerate().map(|(ci, (cat, _))| {
            let cat = *cat;
            chip_button(
                ("sc-filter-cat", ci),
                super::super::strings::actions::action_category_label(loc, cat),
                cur_filter == ShortcutFilter::Category(cat),
                t,
            )
            .on_click(model_listener(model, move |this, _, w, cx| {
                this.select_shortcut_filter(ShortcutFilter::Category(cat), w, cx);
            }))
        }))
        .when(counts.has_presets, |d| {
            d.child(
                chip_button(
                    "sc-filter-presets",
                    p_str::preset_shortcut_filter_chip(loc),
                    cur_filter == ShortcutFilter::Presets,
                    t,
                )
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.select_shortcut_filter(ShortcutFilter::Presets, w, cx);
                })),
            )
        })
        .when(counts.has_plugins, |d| {
            d.child(
                chip_button(
                    "sc-filter-plugins",
                    s_ws::plugin_badge(loc),
                    cur_filter == ShortcutFilter::Plugins,
                    t,
                )
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.select_shortcut_filter(ShortcutFilter::Plugins, w, cx);
                })),
            )
        })
}

fn render_shortcut_filter_bar(
    model: &Entity<WindowShell>,
    filter_raw: &str,
    loc: UiLocale,
    window: &Window,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    hstack(SC_GAP_COMPACT)
        .w_full()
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
    recording_id: Option<&'a str>,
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
                    let eff = m.keymap().effective_key(entry.id);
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
                            target_id: entry.id.to_string(),
                            title: super::super::strings::actions::action_title(fctx.loc, entry.id)
                                .to_string(),
                            scope_tag: Some(scope_short_label(entry, fctx.loc)),
                            context_pred: entry.context.to_string(),
                            active_recording: fctx.recording_id,
                        },
                        t,
                        cx,
                    )
                })),
            )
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
    let cur_scheme = m.keymap().scheme;
    let has_any_overrides = !m.keymap().overrides.is_empty();
    let confirm_reset_all = m.is_confirming("reset-all-shortcuts");
    let cur_filter = m.overlays.shortcut_filter;
    let recording_id = m
        .overlays
        .recording_shortcut
        .as_ref()
        .map(|(id, _)| id.clone());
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
        .collect();
    let has_presets = !all_preset_rows.is_empty();
    let all_plugin_rows: Vec<(String, String)> = m
        .plugins()
        .commands()
        .into_iter()
        .map(|(pid, pname, spec)| {
            (
                format!("plugin:{pid}:{}", spec.id),
                format!("{pname} · {}", spec.title),
            )
        })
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
        m,
        cur_filter,
        ShortcutFilter::Plugins,
        &filter_tokens,
        p_str::PRESET_SHORTCUT_KEYWORDS,
    );
    let plugin_rows = filter_custom_shortcut_rows(
        all_plugin_rows,
        m,
        cur_filter,
        ShortcutFilter::Presets,
        &filter_tokens,
        s_ws::PLUGIN_SHORTCUT_KEYWORDS,
    );

    let rec_str = recording_id.as_deref();
    let custom_row = |badge: &'static str| {
        move |(target_id, title): (String, String)| {
            render_shortcut_recorder_row(
                model,
                m,
                ShortcutRowSpec {
                    target_id,
                    title,
                    scope_tag: Some(badge),
                    context_pred: "Workspace".into(),
                    active_recording: rec_str,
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
            recording_id: rec_str,
            loc,
        },
        t,
        cx,
    );
    let no_matches =
        category_sections.is_empty() && preset_rows.is_empty() && plugin_rows.is_empty();
    let filter_bar = render_shortcut_filter_bar(model, &filter_raw, loc, window, t, cx);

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
    context_pred: String,
    active_recording: Option<&'a str>,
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
        context_pred,
        active_recording,
    } = spec;
    let loc = m.ui_locale();
    let fonts = ThemeFonts::of(cx);
    let is_recording = active_recording == Some(target_id.as_str());
    let is_overridden = m.keymap().is_overridden(&target_id);
    let effective = m.keymap().effective_key(&target_id);
    let has_binding = !effective.is_empty();
    let key_text = if is_recording {
        s_ws::press_combo_placeholder(loc).to_string()
    } else if effective.is_empty() {
        s_ws::unbound_label(loc).to_string()
    } else {
        let formatted = keymap::format_keystroke_display(&effective, IS_MACOS);
        if formatted.is_empty() {
            effective
        } else {
            formatted
        }
    };

    let id_rec = target_id.clone();
    let id_unbind = target_id.clone();
    let id_reset = target_id.clone();
    let row_btn_id = SharedString::from(format!("sc-rec:{target_id}"));
    let unbind_btn_id = SharedString::from(format!("sc-unb:{target_id}"));
    let reset_btn_id = SharedString::from(format!("sc-rst:{target_id}"));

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
                        .text_color(if is_recording { t.text } else { t.text_muted }),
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
                .gap(px(SC_GAP_COMPACT))
                .when(has_binding, |d| {
                    d.child(
                        div()
                            .id(unbind_btn_id)
                            .h(t.control_h_sm)
                            .px(px(SC_GAP_COMPACT))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(t.radius_sm)
                            .cursor_pointer()
                            .text_size(t.text_xs)
                            .text_color(t.text_faint)
                            .whitespace_nowrap()
                            .hover(|s| s.bg(t.hover).text_color(t.text))
                            .active(|s| s.bg(t.selected))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(model_listener(model, move |this, _, w, cx| {
                                if this.overlays.recording_shortcut.as_ref().map(|(k, _)| k)
                                    == Some(&id_unbind)
                                {
                                    this.stop_recording_shortcut(w, cx);
                                }
                                let Some(wb) = this.app.workbench_mut().unbind_shortcut(&id_unbind)
                                else {
                                    this.shortcut_save_failed(cx);
                                    return;
                                };
                                this.apply_workbench_changes(wb, Some(w), cx);
                            }))
                            .child(s_ws::unbind_btn(loc)),
                    )
                })
                .when(is_overridden, |d| {
                    d.child(
                        chip_button(reset_btn_id, s_ws::reset_btn(loc), false, t).on_click(
                            model_listener(model, move |this, _, w, cx| {
                                if this.overlays.recording_shortcut.as_ref().map(|(k, _)| k)
                                    == Some(&id_reset)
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
                .child(
                    div()
                        .id(row_btn_id)
                        .h(t.control_h_sm)
                        .min_w(px(SC_KEY_BTN_MIN_W))
                        .px(px(crate::theme::SPACE_SM))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(t.radius_sm)
                        .cursor_pointer()
                        .whitespace_nowrap()
                        .font_family(if is_recording || !has_binding {
                            fonts.ui
                        } else {
                            fonts.mono
                        })
                        .text_size(t.text_sm)
                        .bg(if is_recording {
                            t.selected
                        } else {
                            t.window_bg
                        })
                        .border_1()
                        .border_color(if is_recording || is_overridden {
                            t.accent
                        } else {
                            t.line_strong
                        })
                        .text_color(if is_recording {
                            t.accent
                        } else if !has_binding {
                            t.text_faint
                        } else {
                            t.text
                        })
                        .hover(|s| s.bg(t.hover).border_color(t.accent))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(model_listener(model, move |this, _, w, cx| {
                            if !this.overlays.settings_open
                                || this.overlays.settings_tab != SettingsTab::Shortcuts
                                || this.overlays.dialog.is_some()
                                || this.has_host_consent()
                                || this.has_floating_plugin_modal()
                            {
                                return;
                            }
                            if this
                                .overlays
                                .recording_shortcut
                                .as_ref()
                                .is_some_and(|(id, _)| id == &id_rec)
                            {
                                this.stop_recording_shortcut(w, cx);
                            } else {
                                this.begin_overlay_focus(w, cx);
                                this.overlays.shortcut_conflict = None;
                                this.overlays.recording_shortcut =
                                    Some((id_rec.clone(), context_pred.clone()));
                                this.text_inputs.recorder_focus.focus(w, cx);
                            }
                            this.notify_ui(cx);
                        }))
                        .child(key_text),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::matches_shortcut_filter;

    #[test]
    fn matches_shortcut_filter_matches_titles_keywords_raw_keys_and_display_glyphs() {
        let toks =
            |q: &str| -> Vec<String> { q.split_whitespace().map(str::to_lowercase).collect() };
        assert!(matches_shortcut_filter(
            &toks("command palette"),
            "open_palette",
            "Command Palette",
            "mlmb minglin",
            "cmd-p",
        ));
        assert!(matches_shortcut_filter(
            &toks("cmd-p"),
            "open_palette",
            "命令面板",
            "mlmb",
            "cmd-p",
        ));
        if crate::platform::IS_MACOS {
            assert!(matches_shortcut_filter(
                &toks("⌘p"),
                "open_palette",
                "命令面板",
                "mlmb",
                "cmd-p",
            ));
            assert!(matches_shortcut_filter(
                &toks("←"),
                "seek_back",
                "后退",
                "seek",
                "left",
            ));
        }
        assert!(matches_shortcut_filter(
            &toks("截图"),
            "screenshot",
            "截取画面",
            "jietu screenshot 截图",
            "s",
        ));
        assert!(!matches_shortcut_filter(
            &toks("截图"),
            "fullscreen",
            "全屏",
            "quanping",
            "f",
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
            "F",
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
            "cmd-ö",
        ));
    }
}
