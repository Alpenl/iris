//! Diagnostics panel on a plugin's detail page in Settings -> Plugins:
//! last error detail, live `Ledger` quota usage bars, redacted recent log feed,
//! rate-limit drop counter, copy-report clipboard export, and clear action.

use gpui::{
    AnyElement, App, ClipboardItem, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, RenderOnce, Rgba, ScrollHandle, SharedString, StatefulInteractiveElement,
    Styled, Window, div, prelude::FluentBuilder, px, relative,
};
use iris_api::v2::LogLevel;
use iris_app::{MAX_DIAGNOSTIC_LOGS_PER_PLUGIN, PluginLogEntry, QuotaItem, error_code_label};
use iris_core::locale::UiLocale;
use iris_plugin_host::PluginLifecycleSnapshot;

use super::super::WindowShell;
use super::super::kit::copy::CopyButton;
use super::super::kit::form::chip_button;
use super::super::kit::{badge_pill, ellipsis_text, hbetween, hstack, vstack};
use super::super::strings::settings::workspace as s_ws;
use super::super::views::model_listener;
use crate::theme::{SPACE_SM, SPACE_XS, ThemeFonts, ThemeTokens};

const DIAG_LOG_MAX_H: f32 = 180.;
const DIAG_LOG_GAP: f32 = 3.;
const DIAG_TILE_W: f32 = 156.;
const DIAG_TILE_PAD_Y: f32 = 6.;
const DIAG_TELEMETRY_PAD_Y: f32 = 5.;
const DIAG_BAR_H: f32 = 3.;
const DIAG_GRID_GAP: f32 = 6.;
const DIAG_LOG_ROW_PAD_Y: f32 = 3.;

#[derive(IntoElement)]
struct DiagLogScroll {
    plugin_id: String,
    rows: Vec<AnyElement>,
}

impl RenderOnce for DiagLogScroll {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let scroll_state = window.use_keyed_state(
            SharedString::from(format!("pl-diag-log-scroll-state:{}", self.plugin_id)),
            cx,
            |_, _| ScrollHandle::new(),
        );
        let handle = scroll_state.read(cx).clone();
        div()
            .id(SharedString::from(format!(
                "pl-diag-log-scroll:{}",
                self.plugin_id
            )))
            .track_scroll(&handle)
            .w_full()
            .max_h(px(DIAG_LOG_MAX_H))
            .overflow_y_scroll()
            .on_scroll(move |_, _, cx| {
                if f32::from(handle.max_offset().y) > 0. {
                    cx.stop_propagation();
                }
            })
            .flex()
            .flex_col()
            .gap(px(DIAG_LOG_GAP))
            .children(self.rows)
    }
}

fn log_level_badge(level: LogLevel, t: ThemeTokens) -> (&'static str, Rgba) {
    match level {
        LogLevel::Debug => ("DBG", t.text_faint),
        LogLevel::Info => ("INF", t.text_dim),
        LogLevel::Warn => ("WRN", t.accent),
        LogLevel::Error => ("ERR", t.danger),
    }
}

fn render_quota_tile(
    item: &QuotaItem,
    loc: UiLocale,
    t: ThemeTokens,
    mono_font: SharedString,
) -> AnyElement {
    let ratio = item.ratio();
    let bar_col = if ratio >= 0.85 { t.danger } else { t.accent };
    let usage = item.format_usage();
    vstack(SPACE_XS)
        .w(px(DIAG_TILE_W))
        .px(px(SPACE_SM))
        .py(px(DIAG_TILE_PAD_Y))
        .rounded(t.radius_sm)
        .bg(t.panel)
        .border_1()
        .border_color(t.line)
        .child(
            hbetween(DIAG_GRID_GAP)
                .w_full()
                .child(
                    ellipsis_text(loc.pick(item.name, item.report_name))
                        .flex_1()
                        .text_size(t.text_xs)
                        .text_color(t.text_dim),
                )
                .child(
                    div()
                        .flex_none()
                        .font_family(mono_font)
                        .text_size(t.text_xs)
                        .whitespace_nowrap()
                        .text_color(if ratio >= 0.85 {
                            t.danger
                        } else {
                            t.text_muted
                        })
                        .child(usage),
                ),
        )
        .child(
            div()
                .h(px(DIAG_BAR_H))
                .w_full()
                .rounded(t.radius_sm)
                .bg(t.line)
                .child(div().h_full().w(relative(ratio)).bg(bar_col)),
        )
        .into_any_element()
}

fn render_telemetry_tile(
    label: &'static str,
    value: u64,
    accent: bool,
    t: ThemeTokens,
    mono_font: SharedString,
) -> AnyElement {
    hbetween(DIAG_GRID_GAP)
        .w(px(DIAG_TILE_W))
        .px(px(SPACE_SM))
        .py(px(DIAG_TELEMETRY_PAD_Y))
        .rounded(t.radius_sm)
        .bg(t.panel)
        .border_1()
        .border_color(t.line)
        .child(
            ellipsis_text(label)
                .flex_1()
                .text_size(t.text_xs)
                .text_color(t.text_dim),
        )
        .child(
            div()
                .flex_none()
                .font_family(mono_font)
                .text_size(t.text_xs)
                .font_weight(FontWeight::MEDIUM)
                .whitespace_nowrap()
                .text_color(if accent { t.accent } else { t.text })
                .child(value.to_string()),
        )
        .into_any_element()
}

fn render_lifecycle_telemetry(
    tel: &PluginLifecycleSnapshot,
    loc: UiLocale,
    t: ThemeTokens,
    mono_font: SharedString,
    cx: &App,
) -> AnyElement {
    let tiles = [
        (
            s_ws::diag_metric_discovered(loc),
            tel.discovered_count,
            false,
        ),
        (
            s_ws::diag_metric_manifest_reads(loc),
            tel.manifest_reads,
            false,
        ),
        (
            s_ws::diag_metric_wasm_compiles(loc),
            tel.wasm_compiles,
            false,
        ),
        (
            s_ws::diag_metric_cache_hits(loc),
            tel.module_cache_hits,
            false,
        ),
        (
            s_ws::diag_metric_instantiations(loc),
            tel.wasm_instantiations,
            false,
        ),
        (
            s_ws::diag_metric_guest_calls(loc),
            tel.guest_entry_calls,
            false,
        ),
        (
            s_ws::diag_metric_active_instances(loc),
            tel.active_control_instances,
            tel.active_control_instances > 0,
        ),
        (
            s_ws::diag_metric_standby_instances(loc),
            tel.standby_instances,
            tel.standby_instances > 0,
        ),
    ];

    vstack(SPACE_XS)
        .w_full()
        .child(
            hbetween(DIAG_GRID_GAP)
                .w_full()
                .flex_wrap()
                .gap_y(px(SPACE_XS))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(t.text_xs)
                        .text_color(t.text_faint)
                        .child(s_ws::diag_lifecycle_heading(loc)),
                )
                .child(badge_pill(
                    s_ws::diag_lifecycle_safe_mode_badge(loc, tel.safe_mode_active),
                    tel.safe_mode_active,
                    t,
                    cx,
                )),
        )
        .child(
            div()
                .w_full()
                .flex()
                .flex_wrap()
                .gap(px(DIAG_GRID_GAP))
                .children(tiles.into_iter().map(|(label, value, accent)| {
                    render_telemetry_tile(label, value, accent, t, mono_font.clone())
                })),
        )
        .into_any_element()
}

fn render_log_row(
    entry: &PluginLogEntry,
    loc: UiLocale,
    t: ThemeTokens,
    mono_font: SharedString,
) -> AnyElement {
    let (lvl_tag, lvl_col) = log_level_badge(entry.level, t);
    let src_label = s_ws::diagnostic_source_label(loc, entry.source);
    let prefix = match entry.code {
        Some(code) => format!(
            "#{} [{}] [{}]",
            entry.seq,
            src_label,
            error_code_label(loc, code)
        ),
        None => format!("#{} [{}]", entry.seq, src_label),
    };
    hstack(DIAG_GRID_GAP)
        .w_full()
        .items_start()
        .px(px(DIAG_GRID_GAP))
        .py(px(DIAG_LOG_ROW_PAD_Y))
        .rounded(t.radius_sm)
        .bg(t.panel)
        .child(
            div()
                .flex_none()
                .font_family(mono_font.clone())
                .text_size(t.text_xs)
                .font_weight(FontWeight::MEDIUM)
                .text_color(lvl_col)
                .whitespace_nowrap()
                .child(lvl_tag),
        )
        .child(
            div()
                .flex_none()
                .font_family(mono_font.clone())
                .text_size(t.text_xs)
                .text_color(t.text_faint)
                .whitespace_nowrap()
                .child(prefix),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .font_family(mono_font)
                .text_size(t.text_xs)
                .text_color(if entry.level == LogLevel::Error {
                    t.danger
                } else {
                    t.text_muted
                })
                .child(entry.message.clone()),
        )
        .into_any_element()
}

pub(super) fn render_plugin_diagnostics_panel(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    plugin_id: &str,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let loc = m.ui_locale();
    let mono_font = ThemeFonts::of(cx).mono;
    let snap = m.plugins().window().plugin_diagnostics(plugin_id);
    let telemetry = m.plugins().telemetry();
    let pid_copy = plugin_id.to_owned();
    let pid_clear = plugin_id.to_owned();
    let inst_short = snap.installation_id.as_deref().map(|id| {
        let short: String = id.chars().take(8).collect();
        s_ws::diag_instance_badge(loc, &short)
    });

    let header = hbetween(SPACE_SM)
        .w_full()
        .flex_wrap()
        .gap_y(px(DIAG_GRID_GAP))
        .child(
            hstack(DIAG_GRID_GAP)
                .flex_1()
                .min_w_0()
                .when_some(inst_short, |d, inst| {
                    d.child(badge_pill(inst, false, t, cx))
                }),
        )
        .child(
            hstack(5.)
                .flex_shrink_0()
                .max_w_full()
                .flex_wrap()
                .child(
                    chip_button("pl-diag-refresh", s_ws::diag_refresh_btn(loc), false, t).on_click(
                        model_listener(model, |this, _, _, cx| {
                            this.notify_ui(cx);
                        }),
                    ),
                )
                .child(CopyButton::new(
                    SharedString::from(format!("pl-diag-copy:{plugin_id}")),
                    s_ws::diag_copy_btn(loc),
                    loc,
                    t,
                    model,
                    move |this, cx| {
                        if this.overlays.plugin_detail.as_deref() != Some(pid_copy.as_str())
                            || !this.is_plugin_diagnostics_open(&pid_copy)
                            || !this.plugins().list().iter().any(|p| p.id == pid_copy)
                        {
                            return false;
                        }
                        let report = this.plugins().window().format_plugin_diagnostics(&pid_copy);
                        cx.write_to_clipboard(ClipboardItem::new_string(report));
                        true
                    },
                ))
                .child(
                    chip_button("pl-diag-clear", s_ws::diag_clear_btn(loc), false, t).on_click(
                        model_listener(model, move |this, _, _, cx| {
                            this.plugins().window().clear_plugin_diagnostics(&pid_clear);
                            this.notify_ui(cx);
                        }),
                    ),
                ),
        );

    let last_error_box = snap.last_error.as_ref().map(|err| {
        let title = s_ws::diag_last_error_title(
            loc,
            err.code.map(|code| error_code_label(loc, code)),
            s_ws::diagnostic_source_label(loc, err.source),
        );
        vstack(DIAG_LOG_GAP)
            .w_full()
            .px(px(SPACE_SM))
            .py(px(DIAG_TILE_PAD_Y))
            .rounded(t.radius_sm)
            .bg(t.panel)
            .border_1()
            .border_color(t.danger)
            .child(
                div()
                    .text_size(t.text_xs)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.danger)
                    .child(title),
            )
            .child(
                div()
                    .font_family(mono_font.clone())
                    .text_size(t.text_xs)
                    .text_color(t.text)
                    .child(err.message.clone()),
            )
            .into_any_element()
    });

    let quota_tiles: Vec<AnyElement> = snap
        .quotas
        .iter()
        .map(|q| render_quota_tile(q, loc, t, mono_font.clone()))
        .collect();
    let log_rows: Vec<AnyElement> = snap
        .entries
        .iter()
        .rev()
        .map(|entry| render_log_row(entry, loc, t, mono_font.clone()))
        .collect();
    let log_count = snap.entries.len();
    let dropped_logs = snap.dropped_logs;

    vstack(SPACE_SM)
        .w_full()
        .p(px(SPACE_SM))
        .rounded(t.radius_sm)
        .bg(t.window_bg)
        .border_1()
        .border_color(t.line)
        .child(header)
        .when_some(last_error_box, |d, el| d.child(el))
        .child(render_lifecycle_telemetry(
            &telemetry,
            loc,
            t,
            mono_font.clone(),
            cx,
        ))
        .when(!quota_tiles.is_empty(), |d| {
            d.child(
                vstack(SPACE_XS)
                    .w_full()
                    .child(
                        div()
                            .text_size(t.text_xs)
                            .text_color(t.text_faint)
                            .child(s_ws::diag_quotas_heading(loc)),
                    )
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_wrap()
                            .gap(px(DIAG_GRID_GAP))
                            .children(quota_tiles),
                    ),
            )
        })
        .child(
            vstack(SPACE_XS)
                .w_full()
                .child(
                    hbetween(DIAG_GRID_GAP)
                        .w_full()
                        .flex_wrap()
                        .gap_y(px(SPACE_XS))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(t.text_xs)
                                .text_color(t.text_faint)
                                .child(s_ws::diag_recent_logs_heading(
                                    loc,
                                    log_count,
                                    MAX_DIAGNOSTIC_LOGS_PER_PLUGIN,
                                )),
                        )
                        .when(dropped_logs > 0, |row| {
                            row.child(badge_pill(
                                s_ws::diag_dropped_badge(loc, dropped_logs),
                                true,
                                t,
                                cx,
                            ))
                        }),
                )
                .child(if log_rows.is_empty() {
                    div()
                        .w_full()
                        .px(px(SPACE_SM))
                        .py(px(SPACE_SM))
                        .rounded(t.radius_sm)
                        .bg(t.panel)
                        .text_size(t.text_xs)
                        .text_color(t.text_faint)
                        .child(s_ws::diag_empty_logs(loc))
                        .into_any_element()
                } else {
                    DiagLogScroll {
                        plugin_id: plugin_id.to_owned(),
                        rows: log_rows,
                    }
                    .into_any_element()
                }),
        )
        .into_any_element()
}
