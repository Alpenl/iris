//! About page: real version header with honest offline update status, project
//! & security links, and local diagnostics/log reveal actions.

use super::{SettingsWindow, chevron_row, cmd_button, tr, types::SettingsCommand};
use crate::ui::kit::{self, ButtonVariant, ThemeTokens};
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
    let action = |id: &str, btn_id: &'static str, title, desc, btn_label, disabled, cmd| {
        view.render_action_row(
            id,
            title,
            Some(desc),
            cmd_button(
                btn_id,
                btn_label,
                ButtonVariant::Secondary,
                disabled,
                cmd,
                t,
                cx,
            )
            .into_any_element(),
            t,
        )
    };
    items.push(action(
        "settings-about-export-diag",
        "settings-about-export-diag-btn",
        tr(english, "导出离线诊断包", "Export offline diagnostics"),
        tr(
            english,
            "导出本机摘要，不含账号凭据与文件名",
            "Saves local summary without account credentials or filenames",
        ),
        tr(english, "导出", "Export"),
        false,
        SettingsCommand::ExportDiagnostics,
    ));
    for (id, btn_id, title, avail, on_desc, off_desc, cmd) in [
        (
            "settings-about-run-log",
            "settings-about-run-log-btn",
            tr(english, "运行日志", "Runtime log"),
            about.run_log_available,
            tr(
                english,
                "在文件管理器中显示运行日志",
                "Open log location in file manager",
            ),
            tr(
                english,
                "当前尚无已落盘的运行日志",
                "No runtime log file recorded yet",
            ),
            SettingsCommand::RevealRunLog,
        ),
        (
            "settings-about-events-log",
            "settings-about-events-log-btn",
            tr(english, "诊断事件", "Diagnostic events"),
            about.events_log_available,
            tr(
                english,
                "供开发者排查问题的本机结构化事件",
                "Structured local events for troubleshooting",
            ),
            tr(
                english,
                "当前尚无已落盘的诊断事件",
                "No diagnostic event file recorded yet",
            ),
            SettingsCommand::RevealEventsLog,
        ),
    ] {
        items.push(action(
            id,
            btn_id,
            title,
            if avail { on_desc } else { off_desc },
            tr(english, "显示位置", "Reveal"),
            !avail,
            cmd,
        ));
    }

    items
}
