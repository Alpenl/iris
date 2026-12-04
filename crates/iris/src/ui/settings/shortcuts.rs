//! Interactive keyboard shortcut settings tab: 4 `KeymapScheme` switcher,
//! keystroke recorder interceptor, scope conflict alerts, and rebindable rows.

use gpui::{
    App, ClipboardItem, Context, Div, Entity, InteractiveElement, IntoElement, KeyDownEvent,
    MouseButton, ParentElement, Rgba, SharedString, StatefulInteractiveElement, Styled, Window,
    div, prelude::FluentBuilder, px,
};
use iris_app::ShortcutRecordOutcome;
use iris_core::keymap::{self, ConflictTarget, KeymapScheme};
use iris_core::locale::UiLocale;

use super::super::WindowShell;
use super::super::kit::form::{chip_button, segmented};
use super::super::kit::text_field::{TextFieldKind, TextFieldSpec, render_text_field};
use super::super::kit::{ButtonSize, ButtonVariant, badge_pill, button, hstack, section_label};
use super::super::state::ShortcutConflictInfo;
use super::super::strings::settings::{self as s_str, workspace as s_ws};
use super::super::views::model_listener;
use crate::assets::Icon;
use crate::platform::IS_MACOS;
use crate::theme::{FONT_MONO, FONT_UI, ThemeTokens};

fn scope_short_label(entry: &keymap::ActionEntry, loc: UiLocale) -> &'static str {
    let ctxs = entry.gpui_contexts(entry.default_key);
    let has_v = ctxs.iter().any(|c| c.contains("video"));
    let has_a = ctxs.iter().any(|c| c.contains("audio"));
    let has_i = ctxs.iter().any(|c| c.contains("image"));
    s_ws::shortcut_scope_label(loc, has_v, has_a, has_i, entry.context.contains("Viewport"))
}

impl WindowShell {
    pub(super) fn handle_shortcut_recorder_key(
        &mut self,
        ev: &KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
                self.overlays.recording_shortcut = None;
                self.overlays.shortcut_conflict = None;
                self.focus.focus(w);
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
                let other =
                    super::super::strings::actions::describe_conflict(loc, &target, self.presets());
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
            ShortcutRecordOutcome::Bound { display, changes } => {
                let loc = self.ui_locale();
                self.overlays.recording_shortcut = None;
                self.overlays.shortcut_conflict = None;
                self.focus.focus(w);
                self.apply_workbench_changes(changes, Some(w), cx);
                self.show_toast(s_ws::shortcut_bound_toast(loc, &display), cx);
            }
        }
        cx.stop_propagation();
    }
}

type ActionGroups = Vec<(keymap::ActionCategory, Vec<&'static keymap::ActionEntry>)>;

/// Built-in keymap actions grouped by category, in first-seen order.
fn grouped_actions() -> ActionGroups {
    let mut categories: ActionGroups = Vec::new();
    for entry in keymap::actions() {
        if let Some((_, list)) = categories.iter_mut().find(|(c, _)| *c == entry.category) {
            list.push(entry);
        } else {
            categories.push((entry.category, vec![entry]));
        }
    }
    categories
}

/// Human label for the target currently being recorded.
fn recording_label(m: &WindowShell, rec: &str) -> String {
    let loc = m.ui_locale();
    if keymap::find_action(rec).is_some() {
        super::super::strings::actions::action_title(loc, rec).to_string()
    } else if let Some(pid) = rec.strip_prefix("preset:") {
        s_ws::switch_to_preset_title(
            loc,
            super::super::strings::presets::preset_name_by_id(loc, m.presets(), pid),
        )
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
    div().flex().flex_col().gap(px(4.)).child(
        section_label(label, t)
            .pb(px(4.))
            .border_b_1()
            .border_color(t.line),
    )
}

/// Inline notice strip used for the recording and conflict banners.
fn banner(border: Rgba, bg: Rgba, t: ThemeTokens) -> Div {
    div()
        .px(px(10.))
        .py(px(7.))
        .rounded(t.radius_md)
        .bg(bg)
        .border_1()
        .border_color(border)
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
}

fn scheme_header(
    model: &Entity<WindowShell>,
    cur_scheme: KeymapScheme,
    has_any_overrides: bool,
    confirm_reset_all: bool,
    loc: UiLocale,
    t: ThemeTokens,
) -> impl IntoElement {
    let reset_all_btn = button(
        "reset-all-shortcuts",
        if confirm_reset_all {
            s_str::confirm_again(loc)
        } else {
            s_ws::reset_all_shortcuts_btn(loc)
        },
        if confirm_reset_all {
            ButtonVariant::Danger
        } else if has_any_overrides {
            ButtonVariant::Secondary
        } else {
            ButtonVariant::Ghost
        },
        ButtonSize::Sm,
        t,
    )
    .on_click(model_listener(model, |this, _, w, cx| {
        if !this.confirm_destructive("reset-all-shortcuts", cx) {
            return;
        }
        this.overlays.recording_shortcut = None;
        this.overlays.shortcut_conflict = None;
        let wb = this.app.workbench_mut().reset_all_shortcuts();
        this.focus.focus(w);
        this.apply_workbench_changes(wb, Some(w), cx);
        let cur = this.ui_locale();
        this.show_toast(s_ws::reset_all_shortcuts_toast(cur), cx);
    }));

    let title_row = div()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(t.text_md)
                        .text_color(t.text)
                        .child(s_ws::shortcuts_heading(loc)),
                )
                .child(div().text_size(t.text_sm).text_color(t.text_faint).child(
                    super::super::strings::actions::keymap_scheme_description(loc, cur_scheme),
                )),
        )
        .child(
            hstack(6.)
                .flex_none()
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
                                    this.overlays.recording_shortcut = None;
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
            if this.overlays.recording_shortcut.take().is_some() {
                this.focus.focus(w);
            }
            this.overlays.shortcut_conflict = None;
            let wb = this.app.workbench_mut().set_keymap_scheme(scheme);
            this.apply_workbench_changes(wb, Some(w), cx);
            let cur = this.ui_locale();
            let name = super::super::strings::actions::keymap_scheme_label(cur, scheme);
            this.show_toast(s_ws::keymap_scheme_switched_toast(cur, name), cx);
        },
    );
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .pb(px(12.))
        .border_b_1()
        .border_color(t.line)
        .child(title_row)
        .child(switcher)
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
                .text_size(t.text_sm)
                .text_color(t.text)
                .child(s_ws::recording_banner_text(loc, &rec_label)),
        )
        .child(
            hstack(6.)
                .flex_none()
                .child(
                    chip_button("unbind-rec-banner", s_ws::unbind_btn(loc), false, t).on_click(
                        model_listener(model, move |this, _, w, cx| {
                            this.overlays.recording_shortcut = None;
                            this.overlays.shortcut_conflict = None;
                            let wb = this.app.workbench_mut().unbind_shortcut(&rec_id);
                            this.focus.focus(w);
                            this.apply_workbench_changes(wb, Some(w), cx);
                            let cur = this.ui_locale();
                            this.show_toast(s_ws::unbound_shortcut_toast(cur), cx);
                        }),
                    ),
                )
                .child(
                    chip_button("cancel-rec-banner", s_str::cancel_label(loc), false, t).on_click(
                        model_listener(model, |this, _, w, cx| {
                            this.overlays.recording_shortcut = None;
                            this.focus.focus(w);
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
                .min_w(px(0.))
                .text_size(t.text_sm)
                .text_color(t.danger)
                .child(conflict.message),
        )
        .child(
            hstack(6.)
                .flex_none()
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
                                    this.overlays.recording_shortcut = None;
                                    this.overlays.shortcut_conflict = None;
                                    this.focus.focus(w);
                                    this.apply_workbench_changes(wb, Some(w), cx);
                                    let cur = this.ui_locale();
                                    this.show_toast(
                                        s_ws::overrode_shortcut_toast(cur, &disp_for_override),
                                        cx,
                                    );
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
                                    ConflictTarget::Preset(pid) => {
                                        super::super::strings::presets::preset_name_by_id(
                                            cur,
                                            this.presets(),
                                            pid,
                                        )
                                        .to_string()
                                    }
                                    ConflictTarget::Plugin(pref) => pref.clone(),
                                    ConflictTarget::Other(other) => other.clone(),
                                    ConflictTarget::Reserved(_) => String::new(),
                                };
                                if !needle.is_empty() {
                                    this.overlays.recording_shortcut = None;
                                    this.focus.focus(w);
                                    this.set_form_value("settings:shortcut-filter", needle);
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
    let display = if effective_key.is_empty() {
        String::new()
    } else {
        keymap::format_keystroke_display(effective_key, IS_MACOS)
    };
    let hay = format!(
        "{} {} {} {} {}",
        title.to_lowercase(),
        target_id.to_lowercase(),
        keywords.to_lowercase(),
        effective_key.to_lowercase(),
        display.to_lowercase()
    );
    tokens.iter().all(|tok| hay.contains(tok))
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
    let recording_id = m
        .overlays
        .recording_shortcut
        .as_ref()
        .map(|(id, _)| id.clone());
    let conflict_info = m.overlays.shortcut_conflict.clone();
    let filter_raw = m.form_value("settings:shortcut-filter").trim().to_string();
    let filter_tokens: Vec<String> = filter_raw
        .split_whitespace()
        .map(str::to_lowercase)
        .filter(|s| !s.is_empty())
        .collect();

    let preset_rows: Vec<(String, String)> = m
        .presets()
        .list()
        .iter()
        .map(|p| {
            (
                format!("preset:{}", p.id),
                s_ws::switch_to_preset_title(
                    loc,
                    super::super::strings::presets::preset_name(loc, p),
                ),
            )
        })
        .filter(|(id, title)| {
            matches_shortcut_filter(
                &filter_tokens,
                id,
                title,
                s_ws::PRESET_SHORTCUT_KEYWORDS,
                &m.keymap().effective_key(id),
            )
        })
        .collect();

    let plugin_rows: Vec<(String, String)> = m
        .plugins()
        .commands()
        .into_iter()
        .map(|(pid, pname, spec)| {
            (
                format!("plugin:{pid}:{}", spec.id),
                format!("{pname} · {}", spec.title),
            )
        })
        .filter(|(id, title)| {
            matches_shortcut_filter(
                &filter_tokens,
                id,
                title,
                s_ws::PLUGIN_SHORTCUT_KEYWORDS,
                &m.keymap().effective_key(id),
            )
        })
        .collect();

    let rec_str = recording_id.as_deref();
    let custom_row = |badge: &'static str| {
        move |(target_id, title): (String, String)| {
            render_shortcut_recorder_row(
                model,
                m,
                target_id,
                title,
                Some(badge),
                "Workspace".into(),
                rec_str,
                t,
            )
        }
    };
    let category_sections: Vec<_> = grouped_actions()
        .into_iter()
        .filter_map(|(cat, entries)| {
            let filtered: Vec<_> = entries
                .into_iter()
                .filter(|entry| {
                    let title = super::super::strings::actions::action_title(loc, entry.id);
                    let kw = super::super::strings::actions::action_search_keywords(entry.id);
                    let eff = m.keymap().effective_key(entry.id);
                    matches_shortcut_filter(&filter_tokens, entry.id, title, kw, &eff)
                })
                .collect();
            if filtered.is_empty() {
                return None;
            }
            Some(
                rows_section(
                    super::super::strings::actions::action_category_label(loc, cat),
                    t,
                )
                .children(filtered.into_iter().map(|entry| {
                    render_shortcut_recorder_row(
                        model,
                        m,
                        entry.id.to_string(),
                        super::super::strings::actions::action_title(loc, entry.id).to_string(),
                        Some(scope_short_label(entry, loc)),
                        entry.context.to_string(),
                        rec_str,
                        t,
                    )
                })),
            )
        })
        .collect();
    let no_matches =
        category_sections.is_empty() && preset_rows.is_empty() && plugin_rows.is_empty();

    let filter_bar = hstack(6.)
        .child(div().flex_1().min_w(px(0.)).child(render_text_field(
            model,
            TextFieldSpec {
                id: "shortcut-filter-input".into(),
                kind: TextFieldKind::Form {
                    key: "settings:shortcut-filter".into(),
                    seed: None,
                    secret: false,
                    on_enter: None,
                },
                placeholder: s_ws::shortcut_filter_placeholder(loc).into(),
                height: px(28.),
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
                        this.set_form_value("settings:shortcut-filter", "");
                        this.notify_ui(cx);
                    }),
                ),
            )
        });

    div()
        .flex()
        .flex_col()
        .gap(px(14.))
        .child(scheme_header(
            model,
            cur_scheme,
            has_any_overrides,
            confirm_reset_all,
            loc,
            t,
        ))
        .child(filter_bar)
        .when_some(rec_str, |d, rec| {
            d.child(recording_banner(
                model,
                rec.to_string(),
                recording_label(m, rec),
                loc,
                t,
            ))
        })
        .when_some(conflict_info, |d, info| {
            d.child(conflict_banner(model, info, loc, t))
        })
        .when(no_matches, |d| {
            d.child(
                div()
                    .py(px(16.))
                    .text_size(t.text_sm)
                    .text_color(t.text_faint)
                    .child(s_ws::shortcut_no_matches(loc)),
            )
        })
        .children(category_sections)
        .when(!preset_rows.is_empty(), |d| {
            d.child(
                rows_section(s_ws::preset_shortcuts_section(loc), t)
                    .pt(px(4.))
                    .children(
                        preset_rows
                            .into_iter()
                            .map(custom_row(s_ws::preset_badge(loc))),
                    ),
            )
        })
        .when(!plugin_rows.is_empty(), |d| {
            d.child(
                rows_section(s_ws::plugin_shortcuts_section(loc), t)
                    .pt(px(4.))
                    .children(
                        plugin_rows
                            .into_iter()
                            .map(custom_row(s_ws::plugin_badge(loc))),
                    ),
            )
        })
}

#[allow(clippy::too_many_arguments)]
fn render_shortcut_recorder_row(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    target_id: String,
    title: String,
    scope_tag: Option<&'static str>,
    context_pred: String,
    active_recording: Option<&str>,
    t: ThemeTokens,
) -> impl IntoElement {
    let loc = m.ui_locale();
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
        .min_h(t.row_h)
        .py(px(2.))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(10.))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .items_center()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(t.text_md)
                        .text_color(if is_recording { t.text } else { t.text_muted })
                        .truncate()
                        .child(title),
                )
                .when_some(scope_tag, |d, tag| d.child(badge_pill(tag, false, t))),
        )
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(6.))
                .when(has_binding, |d| {
                    d.child(
                        chip_button(unbind_btn_id, s_ws::unbind_btn(loc), false, t).on_click(
                            model_listener(model, move |this, _, w, cx| {
                                if this.overlays.recording_shortcut.as_ref().map(|(k, _)| k)
                                    == Some(&id_unbind)
                                {
                                    this.overlays.recording_shortcut = None;
                                    this.focus.focus(w);
                                }
                                let wb = this.app.workbench_mut().unbind_shortcut(&id_unbind);
                                this.apply_workbench_changes(wb, Some(w), cx);
                            }),
                        ),
                    )
                })
                .when(is_overridden, |d| {
                    d.child(
                        chip_button(reset_btn_id, s_ws::reset_btn(loc), false, t).on_click(
                            model_listener(model, move |this, _, w, cx| {
                                if this.overlays.recording_shortcut.as_ref().map(|(k, _)| k)
                                    == Some(&id_reset)
                                {
                                    this.overlays.recording_shortcut = None;
                                    this.focus.focus(w);
                                }
                                let wb = this.app.workbench_mut().reset_shortcut_binding(&id_reset);
                                this.apply_workbench_changes(wb, Some(w), cx);
                            }),
                        ),
                    )
                })
                .child(
                    div()
                        .id(row_btn_id)
                        .h(t.control_h_sm)
                        .min_w(px(68.))
                        .px(px(8.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(t.radius_sm)
                        .cursor_pointer()
                        .font_family(if is_recording || !has_binding {
                            FONT_UI
                        } else {
                            FONT_MONO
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
                            if is_recording {
                                this.overlays.recording_shortcut = None;
                                this.focus.focus(w);
                            } else {
                                this.text_inputs.active_form_key = None;
                                this.overlays.shortcut_conflict = None;
                                this.overlays.recording_shortcut =
                                    Some((id_rec.clone(), context_pred.clone()));
                                this.text_inputs.recorder_focus.focus(w);
                            }
                            this.notify_ui(cx);
                        }))
                        .child(key_text),
                ),
        )
}
