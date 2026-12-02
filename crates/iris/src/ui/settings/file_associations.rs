//! "文件关联与默认播放器" section of the appearance/general settings tab.
//!
//! Renders platform-appropriate UI via `crate::platform` without OS-specific
//! `#[cfg]` branches in the UI layer.

use gpui::{
    AnyElement, Entity, IntoElement, ParentElement, StatefulInteractiveElement, Styled, div,
    prelude::FluentBuilder, px,
};
use iris_core::library::media_extensions;

use super::super::WindowShell;
use super::super::kit::{
    ButtonSize, ButtonVariant, badge_pill, button, hbetween, section_label, surface_card, vstack,
};
use super::super::strings::chrome::{
    FILE_ASSOC_MACOS_GUIDANCE, FILE_ASSOC_REGISTER_OPEN_BTN, FILE_ASSOC_SECTION_TITLE,
    FILE_ASSOC_UNREGISTER_BTN,
};
use super::super::views::model_listener;
use crate::platform::{self, FileAssociationStatus, FileAssociationSupport};
use crate::theme::{FONT_MONO, ThemeTokens};

pub(super) fn render_file_associations_section(
    model: &Entity<WindowShell>,
    status: Option<&FileAssociationStatus>,
    t: ThemeTokens,
) -> AnyElement {
    let ext_count = media_extensions().count();
    let body: AnyElement = match platform::file_association_support() {
        FileAssociationSupport::Windows => {
            let (badge_text, badge_accent, desc, other_path, show_remove) = match status {
                Some(FileAssociationStatus::Registered) => (
                    "已注册",
                    true,
                    format!(
                        "当前程序已向当前用户注册全部 {ext_count} 种音视频与图片格式，可在 Windows「默认应用」中将 Iris 设为默认播放器"
                    ),
                    None,
                    true,
                ),
                Some(FileAssociationStatus::RegisteredOtherPath(path)) => (
                    "指向其他位置",
                    false,
                    "当前系统文件关联指向其他目录的 Iris 程序，点击下方按钮可更新为当前程序并打开默认应用设置".into(),
                    Some(path.display().to_string()),
                    true,
                ),
                Some(FileAssociationStatus::NotRegistered) | None => (
                    "未注册",
                    false,
                    format!(
                        "尚未写入当前用户（HKCU）文件关联；支持全部 {ext_count} 种音视频与图片格式，无需管理员权限"
                    ),
                    None,
                    false,
                ),
            };

            let register_btn = button(
                "file-assoc-register-btn",
                FILE_ASSOC_REGISTER_OPEN_BTN,
                ButtonVariant::Primary,
                ButtonSize::Md,
                t,
            )
            .on_click(model_listener(model, |this, _, _, cx| {
                match platform::register_file_associations() {
                    Ok(()) => {
                        this.overlays.file_association_status =
                            Some(platform::file_association_status());
                        this.notify_ui(cx);
                        match platform::open_default_apps_settings() {
                            Ok(()) => this.show_toast(
                                "已注册文件关联，请在系统默认应用中将 Iris 设为默认播放器",
                                cx,
                            ),
                            Err(err) => this.show_error_toast(
                                format!("已注册文件关联，但未能打开系统默认应用设置 · {err}"),
                                cx,
                            ),
                        }
                    }
                    Err(err) => {
                        this.overlays.file_association_status =
                            Some(platform::file_association_status());
                        this.notify_ui(cx);
                        this.show_error_toast(format!("注册文件关联失败 · {err}"), cx);
                    }
                }
            }));

            let actions = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .child(register_btn)
                .when(show_remove, |d| {
                    d.child(
                        button(
                            "file-assoc-unregister-btn",
                            FILE_ASSOC_UNREGISTER_BTN,
                            ButtonVariant::Secondary,
                            ButtonSize::Md,
                            t,
                        )
                        .on_click(model_listener(model, |this, _, _, cx| {
                            match platform::unregister_file_associations() {
                                Ok(()) => {
                                    this.overlays.file_association_status =
                                        Some(platform::file_association_status());
                                    this.notify_ui(cx);
                                    this.show_toast("已移除文件关联", cx);
                                }
                                Err(err) => {
                                    this.overlays.file_association_status =
                                        Some(platform::file_association_status());
                                    this.notify_ui(cx);
                                    this.show_error_toast(format!("移除文件关联失败 · {err}"), cx);
                                }
                            }
                        })),
                    )
                });

            vstack(8.)
                .child(
                    hbetween(8.)
                        .child(div().text_size(t.text_md).text_color(t.text).child("系统文件关联"))
                        .child(badge_pill(badge_text, badge_accent, t)),
                )
                .child(div().text_size(t.text_sm).text_color(t.text_faint).child(desc))
                .when_some(other_path, |d, p| {
                    d.child(
                        div()
                            .min_w(px(0.))
                            .font_family(FONT_MONO)
                            .text_size(t.text_xs)
                            .text_color(t.text_faint)
                            .truncate()
                            .child(p),
                    )
                })
                .child(actions)
                .into_any_element()
        }
        FileAssociationSupport::MacOs => vstack(8.)
            .child(
                hbetween(8.)
                    .child(div().text_size(t.text_md).text_color(t.text).child("系统默认打开方式"))
                    .child(badge_pill("系统管理", false, t)),
            )
            .child(
                div()
                    .text_size(t.text_sm)
                    .text_color(t.text_faint)
                    .child(format!(
                        "Iris 应用包已声明 {ext_count} 种音视频与图片格式支持，macOS 由系统访达统一管理默认应用："
                    )),
            )
            .child(
                surface_card(4., t).child(
                    div()
                        .text_size(t.text_sm)
                        .text_color(t.text_muted)
                        .child(FILE_ASSOC_MACOS_GUIDANCE),
                ),
            )
            .into_any_element(),
    };

    vstack(10.)
        .pb(px(12.))
        .border_b_1()
        .border_color(t.line)
        .child(section_label(FILE_ASSOC_SECTION_TITLE, t))
        .child(body)
        .into_any_element()
}
