//! About page: real version header with honest offline update status, project
//! & security links, and local diagnostics/log reveal actions.

use super::{
    SettingsWindow,
    types::{AboutLink, SettingsCommand},
};
use crate::ui::kit::{self, ThemeTokens, icons};
use gpui::{
    AccessibleAction, AnyElement, Context, FontWeight, Role, SharedString, div, prelude::*, px,
};

pub(super) fn render_about_page(
    view: &SettingsWindow,
    chevron_right: &'static [u8],
    t: ThemeTokens,
    english: bool,
    cx: &Context<SettingsWindow>,
) -> Vec<AnyElement> {
    let about = &view.state.about;
    let mut items = Vec::new();

    // Header matching `.big` in `mock/index.html`.
    items.push(
        div()
            .w_full()
            .flex_none()
            .pt(px(4.))
            .pb(px(16.))
            .border_b_1()
            .border_color(t.line)
            .flex()
            .items_center()
            .gap(px(14.))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .child(
                        div()
                            .text_size(px((f32::from(t.text_lg) + 3.).round()))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text)
                            .child(format!("Iris {}", about.version)),
                    )
                    .child(
                        div()
                            .text_size(t.text_sm)
                            .text_color(t.text_dim)
                            .child(about.update_status.clone()),
                    ),
            )
            .child(kit::badge(
                if english { "OFFLINE" } else { "离线模式" },
                kit::BadgeTone::Neutral,
                t,
            ))
            .into_any_element(),
    );

    // Links section.
    if !about.links.is_empty() {
        items.push(view.render_section_heading(
            if english { "Links" } else { "相关链接" },
            false,
            t,
        ));
        for link in &about.links {
            items.push(render_link_row(link, chevron_right, t, english, cx));
        }
    }

    // Honest feedback composer link (routes to real offline feedback UI in main window).
    items.push(render_feedback_row(chevron_right, t, english, cx));

    // Diagnostics section (no fake remote error upload!).
    items.push(view.render_section_heading(if english { "Diagnostics" } else { "诊断" }, false, t));

    let entity_export = cx.entity().downgrade();
    items.push(
        view.render_action_row(
            "settings-about-export-diag",
            if english {
                "Export offline diagnostics"
            } else {
                "导出离线诊断包"
            },
            Some(if english {
                "Saves local summary without account credentials or filenames"
            } else {
                "导出本机摘要，不含账号凭据与文件名"
            }),
            kit::Button::secondary(
                "settings-about-export-diag-btn",
                if english { "Export" } else { "导出" },
                t,
            )
            .h(t.control_h_md)
            .on_press(move |window, cx| {
                let _ = entity_export.update(cx, |this, cx| {
                    this.emit(SettingsCommand::ExportDiagnostics, window, cx);
                });
            })
            .into_any_element(),
            t,
        ),
    );

    let entity_run = cx.entity().downgrade();
    items.push(
        view.render_action_row(
            "settings-about-run-log",
            if english {
                "Runtime log"
            } else {
                "运行日志"
            },
            Some(if about.run_log_available {
                if english {
                    "Open log location in file manager"
                } else {
                    "在文件管理器中显示运行日志"
                }
            } else if english {
                "No runtime log file recorded yet"
            } else {
                "当前尚无已落盘的运行日志"
            }),
            kit::Button::secondary(
                "settings-about-run-log-btn",
                if english { "Reveal" } else { "显示位置" },
                t,
            )
            .h(t.control_h_md)
            .disabled(!about.run_log_available)
            .on_press(move |window, cx| {
                let _ = entity_run.update(cx, |this, cx| {
                    this.emit(SettingsCommand::RevealRunLog, window, cx);
                });
            })
            .into_any_element(),
            t,
        ),
    );

    let entity_events = cx.entity().downgrade();
    items.push(
        view.render_action_row(
            "settings-about-events-log",
            if english {
                "Diagnostic events"
            } else {
                "诊断事件"
            },
            Some(if about.events_log_available {
                if english {
                    "Structured local events for troubleshooting"
                } else {
                    "供开发者排查问题的本机结构化事件"
                }
            } else if english {
                "No diagnostic event file recorded yet"
            } else {
                "当前尚无已落盘的诊断事件"
            }),
            kit::Button::secondary(
                "settings-about-events-log-btn",
                if english { "Reveal" } else { "显示位置" },
                t,
            )
            .h(t.control_h_md)
            .disabled(!about.events_log_available)
            .on_press(move |window, cx| {
                let _ = entity_events.update(cx, |this, cx| {
                    this.emit(SettingsCommand::RevealEventsLog, window, cx);
                });
            })
            .into_any_element(),
            t,
        ),
    );

    items
}

fn render_link_row(
    link: &AboutLink,
    chevron_right: &'static [u8],
    t: ThemeTokens,
    english: bool,
    cx: &Context<SettingsWindow>,
) -> AnyElement {
    let title = if english {
        link.label_en.clone()
    } else {
        link.label_zh.clone()
    };
    let desc = if english {
        link.desc_en.clone()
    } else {
        link.desc_zh.clone()
    };
    let url = link.url.clone();
    let url_ax = url.clone();
    let id = SharedString::from(format!("settings-about-link-{}", link.id));
    let entity = cx.entity().downgrade();
    let entity_ax = entity.clone();

    div()
        .id(id.clone())
        .accessibility_id(id)
        .role(Role::Button)
        .aria_label(title.clone())
        .when(!desc.is_empty(), |d| d.aria_description(desc.clone()))
        .cursor_pointer()
        .w_full()
        .flex_none()
        .min_h(px(46.))
        .py(px(7.))
        .border_b_1()
        .border_color(t.line)
        .flex()
        .items_center()
        .gap(px(12.))
        .hover(move |s| s.bg(t.hover))
        .active(move |s| s.bg(t.selected))
        .focus_visible(move |s| s.border_color(t.accent))
        .on_click(move |_, window, cx| {
            let _ = entity.update(cx, |this, cx| {
                this.emit(SettingsCommand::OpenLink(url.clone()), window, cx);
            });
        })
        .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
            let _ = entity_ax.update(cx, |this, cx| {
                this.emit(SettingsCommand::OpenLink(url_ax.clone()), window, cx);
            });
        })
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(t.text_md)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.text)
                        .child(title),
                )
                .when(!desc.is_empty(), |d| {
                    d.child(
                        div()
                            .text_size(t.text_sm)
                            .text_color(t.text_dim)
                            .child(desc),
                    )
                }),
        )
        .child(icons::render_bytes(chevron_right, px(12.), t.text_dim))
        .into_any_element()
}

fn render_feedback_row(
    chevron_right: &'static [u8],
    t: ThemeTokens,
    english: bool,
    cx: &Context<SettingsWindow>,
) -> AnyElement {
    let title = if english {
        "Offline feedback composer"
    } else {
        "离线反馈编辑"
    };
    let desc = if english {
        "Draft and export a local feedback report in the main window"
    } else {
        "在主窗口填写并导出离线反馈报告（不会自动上传）"
    };
    let entity = cx.entity().downgrade();
    let entity_ax = entity.clone();

    div()
        .id("settings-about-feedback")
        .accessibility_id("settings-about-feedback")
        .role(Role::Button)
        .aria_label(title)
        .aria_description(desc)
        .cursor_pointer()
        .w_full()
        .flex_none()
        .min_h(px(46.))
        .py(px(7.))
        .border_b_1()
        .border_color(t.line)
        .flex()
        .items_center()
        .gap(px(12.))
        .hover(move |s| s.bg(t.hover))
        .active(move |s| s.bg(t.selected))
        .focus_visible(move |s| s.border_color(t.accent))
        .on_click(move |_, window, cx| {
            let _ = entity.update(cx, |this, cx| {
                this.emit(SettingsCommand::OpenFeedback, window, cx);
            });
        })
        .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
            let _ = entity_ax.update(cx, |this, cx| {
                this.emit(SettingsCommand::OpenFeedback, window, cx);
            });
        })
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(t.text_md)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.text)
                        .child(title),
                )
                .child(
                    div()
                        .text_size(t.text_sm)
                        .text_color(t.text_dim)
                        .child(desc),
                ),
        )
        .child(icons::render_bytes(chevron_right, px(12.), t.text_dim))
        .into_any_element()
}
