//! Interactive keyboard shortcut settings tab: 3 `KeymapScheme` switcher,
//! keystroke recorder interceptor, scope conflict alerts, and rebindable rows.

use gpui::{
    App, Context, Div, Entity, InteractiveElement, IntoElement, KeyDownEvent, MouseButton,
    ParentElement, Rgba, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};
use iris_app::ShortcutRecordOutcome;
use iris_core::keymap::{self, KeymapScheme};

use super::super::WindowShell;
use super::super::kit::form::{chip_button, segmented};
use super::super::kit::{badge_pill, section_label};
use super::super::views::{DirtyRegions, model_listener};
use crate::platform::IS_MACOS;
use crate::theme::{FONT_MONO, FONT_UI, ThemeTokens};

fn scope_short_label(entry: &keymap::ActionEntry) -> &'static str {
    let ctxs = entry.gpui_contexts(entry.default_key);
    let has_v = ctxs.iter().any(|c| c.contains("video"));
    let has_a = ctxs.iter().any(|c| c.contains("audio"));
    let has_i = ctxs.iter().any(|c| c.contains("image"));
    match (has_v, has_a, has_i) {
        (true, false, true) => "视频/看图",
        (true, true, false) => "视频/音频",
        (true, false, false) => "视频",
        (false, false, true) => "看图",
        _ if entry.context.contains("Viewport") => "视口",
        _ => "全局",
    }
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
        match self.app.record_shortcut_keystroke(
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
                self.notify_regions(
                    DirtyRegions {
                        root: true,
                        settings: true,
                        ..DirtyRegions::NONE
                    },
                    cx,
                );
                return;
            }
            ShortcutRecordOutcome::PassThroughReserved(_) => return,
            ShortcutRecordOutcome::Conflict { display, target } => {
                let other =
                    super::super::strings::actions::describe_conflict(&target, self.presets());
                let warn = format!("无法绑定 {display}：与「{other}」冲突，请选择其他按键");
                self.overlays.shortcut_conflict = Some(warn.clone());
                self.notify_settings(cx);
                self.show_error_toast(warn, cx);
            }
            ShortcutRecordOutcome::Bound { display, changes } => {
                self.overlays.recording_shortcut = None;
                self.overlays.shortcut_conflict = None;
                self.focus.focus(w);
                let regions = self.apply_workbench_changes(changes, Some(w), cx);
                self.notify_regions(regions, cx);
                self.show_toast(format!("已绑定快捷键 · {display}"), cx);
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
    if keymap::find_action(rec).is_some() {
        super::super::strings::actions::action_title(rec).to_string()
    } else if let Some(pid) = rec.strip_prefix("preset:") {
        format!(
            "切换到预设 · {}",
            super::super::strings::presets::preset_name_by_id(m.presets(), pid)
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
    t: ThemeTokens,
) -> impl IntoElement {
    let title_row = div()
        .flex()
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
                        .child("快捷键方案与自定义录制"),
                )
                .child(div().text_size(t.text_sm).text_color(t.text_faint).child(
                    super::super::strings::actions::keymap_scheme_description(cur_scheme),
                )),
        )
        .child(
            chip_button("reset-all-shortcuts", "全部恢复默认", has_any_overrides, t).on_click(
                model_listener(model, |this, _, w, cx| {
                    this.overlays.recording_shortcut = None;
                    this.overlays.shortcut_conflict = None;
                    let wb = this.app.reset_all_shortcuts();
                    this.focus.focus(w);
                    let regions = this.apply_workbench_changes(wb, Some(w), cx);
                    this.notify_regions(regions, cx);
                    this.show_toast("已将全部快捷键恢复为当前方案默认值", cx);
                }),
            ),
        );
    let schemes: Vec<_> = KeymapScheme::ALL
        .iter()
        .map(|&s| (super::super::strings::actions::keymap_scheme_label(s), s))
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
            let wb = this.app.set_keymap_scheme(scheme);
            let regions = this.apply_workbench_changes(wb, Some(w), cx);
            this.notify_regions(regions, cx);
            this.show_toast(
                format!(
                    "已切换快捷键方案 · {}",
                    super::super::strings::actions::keymap_scheme_label(scheme)
                ),
                cx,
            );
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
    rec_label: String,
    t: ThemeTokens,
) -> impl IntoElement {
    banner(t.accent, t.selected, t)
        .child(div().text_size(t.text_sm).text_color(t.text).child(format!(
            "正在录制「{rec_label}」：请直接按下目标按键或组合键，按 Esc 取消"
        )))
        .child(
            chip_button("cancel-rec-banner", "取消", false, t).on_click(model_listener(
                model,
                |this, _, w, cx| {
                    this.overlays.recording_shortcut = None;
                    this.focus.focus(w);
                    this.notify_regions(
                        DirtyRegions {
                            root: true,
                            settings: true,
                            ..DirtyRegions::NONE
                        },
                        cx,
                    );
                },
            )),
        )
}

fn conflict_banner(model: &Entity<WindowShell>, msg: String, t: ThemeTokens) -> impl IntoElement {
    banner(t.danger, t.window_bg, t)
        .child(div().text_size(t.text_sm).text_color(t.danger).child(msg))
        .child(
            chip_button("dismiss-conflict-banner", "知道了", false, t).on_click(model_listener(
                model,
                |this, _, _, cx| {
                    this.overlays.shortcut_conflict = None;
                    this.notify_settings(cx);
                },
            )),
        )
}

pub(super) fn settings_shortcuts(
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let cur_scheme = m.keymap().scheme;
    let has_any_overrides = !m.keymap().overrides.is_empty();
    let recording_id = m
        .overlays
        .recording_shortcut
        .as_ref()
        .map(|(id, _)| id.clone());
    let conflict_msg = m.overlays.shortcut_conflict.clone();

    let preset_rows: Vec<(String, String)> = m
        .presets()
        .list()
        .iter()
        .map(|p| {
            (
                format!("preset:{}", p.id),
                format!(
                    "切换到预设 · {}",
                    super::super::strings::presets::preset_name(p)
                ),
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
    let category_sections = grouped_actions().into_iter().map(|(cat, entries)| {
        rows_section(
            super::super::strings::actions::action_category_label(cat),
            t,
        )
        .children(entries.into_iter().map(|entry| {
            render_shortcut_recorder_row(
                model,
                m,
                entry.id.to_string(),
                super::super::strings::actions::action_title(entry.id).to_string(),
                Some(scope_short_label(entry)),
                entry.context.to_string(),
                rec_str,
                t,
            )
        }))
    });

    div()
        .flex()
        .flex_col()
        .gap(px(14.))
        .child(scheme_header(model, cur_scheme, has_any_overrides, t))
        .when_some(rec_str, |d, rec| {
            d.child(recording_banner(model, recording_label(m, rec), t))
        })
        .when_some(conflict_msg, |d, msg| {
            d.child(conflict_banner(model, msg, t))
        })
        .children(category_sections)
        .child(
            rows_section("工作区预设快捷键", t)
                .pt(px(4.))
                .children(preset_rows.into_iter().map(custom_row("预设"))),
        )
        .when(!plugin_rows.is_empty(), |d| {
            d.child(
                rows_section("启用插件命令快捷键", t)
                    .pt(px(4.))
                    .children(plugin_rows.into_iter().map(custom_row("插件"))),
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
    let is_recording = active_recording == Some(target_id.as_str());
    let is_overridden = m.keymap().is_overridden(&target_id);
    let effective = m.keymap().effective_key(&target_id);
    let key_text = if is_recording {
        "按下组合键…".to_string()
    } else if effective.is_empty() {
        "点击设置".to_string()
    } else {
        let formatted = keymap::format_keystroke_display(&effective, IS_MACOS);
        if formatted.is_empty() {
            effective
        } else {
            formatted
        }
    };

    let id_rec = target_id.clone();
    let id_reset = target_id.clone();
    let row_btn_id = SharedString::from(format!("sc-rec:{target_id}"));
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
                .when(is_overridden, |d| {
                    d.child(
                        chip_button(reset_btn_id, "重置", false, t).on_click(model_listener(
                            model,
                            move |this, _, w, cx| {
                                if this.overlays.recording_shortcut.as_ref().map(|(k, _)| k)
                                    == Some(&id_reset)
                                {
                                    this.overlays.recording_shortcut = None;
                                    this.focus.focus(w);
                                }
                                let wb = this.app.reset_shortcut_binding(&id_reset);
                                let regions = this.apply_workbench_changes(wb, Some(w), cx);
                                this.notify_regions(regions, cx);
                            },
                        )),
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
                        .font_family(if is_recording || key_text == "点击设置" {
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
                        } else if key_text == "点击设置" {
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
                            this.notify_regions(
                                DirtyRegions {
                                    root: true,
                                    settings: true,
                                    ..DirtyRegions::NONE
                                },
                                cx,
                            );
                        }))
                        .child(key_text),
                ),
        )
}
