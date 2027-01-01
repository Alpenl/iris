//! About page: real version header with honest offline update status, project
//! & security links, and local diagnostics/log reveal actions.

use super::{SettingsWindow, chevron_row, tr, types::SettingsCommand};
use crate::ui::kit::{self, ThemeTokens};
use gpui::{AnyElement, Context, SharedString, div, prelude::*, px};

pub(super) fn render_about_page(
    view: &SettingsWindow,
    chevron_right: &'static [u8],
    t: ThemeTokens,
    english: bool,
    cx: &Context<SettingsWindow>,
) -> Vec<AnyElement> {
    let about = &view.state.about;
    let mut items = vec![
        div()
            .w_full()
            .flex_none()
            .pb(px(8.))
            .flex()
            .items_center()
            .gap(px(16.))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(t.text_lg)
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
                tr(english, "离线模式", "OFFLINE"),
                kit::BadgeTone::Neutral,
                t,
            ))
            .into_any_element(),
    ];

    if !about.links.is_empty() {
        items.push(view.render_section_heading(tr(english, "相关链接", "Links"), false, t));
        for link in &about.links {
            let url = link.url.clone();
            let entity = cx.entity().downgrade();
            items.push(chevron_row(
                SharedString::from(format!("settings-about-link-{}", link.id)),
                tr(english, &link.label_zh, &link.label_en)
                    .to_owned()
                    .into(),
                Some(tr(english, &link.desc_zh, &link.desc_en).to_owned().into()),
                chevron_right,
                t,
                move |window, cx| {
                    let _ = entity.update(cx, |this, cx| {
                        this.emit(SettingsCommand::OpenLink(url.clone()), window, cx);
                    });
                },
            ));
        }
    }

    let help = cx.entity().downgrade();
    items.push(chevron_row(
        "settings-about-help".into(),
        tr(english, "帮助与入门", "Getting started").into(),
        Some(
            tr(
                english,
                "查看键盘操作、资料恢复与免登录反馈入口",
                "Find keyboard controls, data recovery and feedback without signing in",
            )
            .into(),
        ),
        chevron_right,
        t,
        move |window, cx| {
            let _ = help.update(cx, |this, cx| {
                this.emit(SettingsCommand::OpenHelp, window, cx);
            });
        },
    ));

    let e_fb = cx.entity().downgrade();
    items.push(chevron_row(
        "settings-about-feedback".into(),
        tr(english, "离线反馈编辑", "Offline feedback composer").into(),
        Some(
            tr(
                english,
                "在主窗口填写并导出离线反馈报告（不会自动上传）",
                "Draft and export a local feedback report in the main window",
            )
            .into(),
        ),
        chevron_right,
        t,
        move |window, cx| {
            let _ = e_fb.update(cx, |this, cx| {
                this.emit(SettingsCommand::OpenFeedback, window, cx);
            });
        },
    ));

    items.push(view.render_section_heading(tr(english, "诊断", "Diagnostics"), false, t));
    let export = (
        "先预览版本、平台与本窗口错误计数，再选择文件夹保存",
        "Review the version, platform and error counts for this window before saving",
    );
    let rows = [
        (
            "settings-about-export-diag",
            "settings-about-export-diag-btn",
            ("导出离线诊断包", "Export offline diagnostics"),
            view.state.general.local_recording.is_some(),
            export,
            (
                "此窗口不记录本机诊断，无法导出摘要",
                "This window does not keep local diagnostics to export",
            ),
            ("导出", "Export"),
            SettingsCommand::ExportDiagnostics,
        ),
        (
            "settings-about-run-log",
            "settings-about-run-log-btn",
            ("运行日志", "Runtime log"),
            about.run_log_available,
            (
                "在文件管理器中显示运行日志",
                "Open log location in file manager",
            ),
            (
                "当前尚无已落盘的运行日志",
                "No runtime log file recorded yet",
            ),
            ("显示位置", "Reveal"),
            SettingsCommand::RevealRunLog,
        ),
        (
            "settings-about-events-log",
            "settings-about-events-log-btn",
            ("诊断事件", "Diagnostic events"),
            about.events_log_available,
            (
                "供开发者排查问题的本机结构化事件",
                "Structured local events for troubleshooting",
            ),
            (
                "当前尚无已落盘的诊断事件",
                "No diagnostic event file recorded yet",
            ),
            ("显示位置", "Reveal"),
            SettingsCommand::RevealEventsLog,
        ),
    ];
    for (id, btn_id, (tzh, ten), avail, on, off, (bzh, ben), cmd) in rows {
        let (dzh, den) = if avail { on } else { off };
        items.push(view.render_cmd_row(
            id,
            btn_id,
            tr(english, tzh, ten),
            Some(tr(english, dzh, den)),
            tr(english, bzh, ben),
            !avail,
            cmd,
            t,
            cx,
        ));
    }

    items
}
