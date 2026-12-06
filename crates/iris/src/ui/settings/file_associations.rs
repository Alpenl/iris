//! File associations & default player section of the General -> Basic settings sub-tab.
//!
//! Renders platform-appropriate UI via `crate::platform` without OS-specific
//! `#[cfg]` branches in the UI layer.

use gpui::{
    AnyElement, App, Entity, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
};
use iris_core::library::media_extensions;
use iris_core::locale::UiLocale;

use super::super::WindowShell;
use super::super::kit::{
    ButtonSize, ButtonVariant, badge_pill, button, hbetween, hstack, section_label, surface_card,
    tip, vstack,
};
use super::super::strings::settings as s_str;
use super::super::views::model_listener;
use crate::platform::{self, FileAssociationStatus, FileAssociationSupport};
use crate::theme::{ThemeFonts, ThemeTokens};

pub(super) fn render_file_associations_section(
    model: &Entity<WindowShell>,
    status: Option<&FileAssociationStatus>,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let mono_font = ThemeFonts::of(cx).mono;
    let ext_count = media_extensions().count();
    let body: AnyElement = match platform::file_association_support() {
        FileAssociationSupport::Windows => {
            let (badge_text, badge_accent, desc, other_path, show_remove) = match status {
                Some(FileAssociationStatus::Registered) => (
                    s_str::file_assoc_registered_badge(loc),
                    true,
                    s_str::file_assoc_registered_desc(loc, ext_count),
                    None,
                    true,
                ),
                Some(FileAssociationStatus::RegisteredOtherPath(path)) => (
                    s_str::file_assoc_other_path_badge(loc),
                    false,
                    s_str::file_assoc_other_path_desc(loc).into(),
                    Some(path.display().to_string()),
                    true,
                ),
                Some(FileAssociationStatus::NotRegistered) | None => (
                    s_str::file_assoc_unregistered_badge(loc),
                    false,
                    s_str::file_assoc_unregistered_desc(loc, ext_count),
                    None,
                    false,
                ),
            };

            let register_btn = button(
                "file-assoc-register-btn",
                s_str::file_assoc_register_open_btn(loc),
                ButtonVariant::Primary,
                ButtonSize::Md,
                t,
            )
            .on_click(model_listener(model, |this, _, _, cx| {
                let cur = this.ui_locale();
                match platform::register_file_associations() {
                    Ok(()) => {
                        this.overlays.file_association_status =
                            Some(platform::file_association_status());
                        this.notify_ui(cx);
                        match platform::open_default_apps_settings() {
                            Ok(()) => {
                                this.show_toast(s_str::file_assoc_register_ok_toast(cur), cx);
                            }
                            Err(err) => this.show_error_toast(
                                s_str::file_assoc_open_default_err_toast(cur, err.message(cur)),
                                cx,
                            ),
                        }
                    }
                    Err(err) => {
                        this.overlays.file_association_status =
                            Some(platform::file_association_status());
                        this.notify_ui(cx);
                        this.show_error_toast(
                            s_str::file_assoc_register_err_toast(cur, err.message(cur)),
                            cx,
                        );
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
                            s_str::file_assoc_unregister_btn(loc),
                            ButtonVariant::Secondary,
                            ButtonSize::Md,
                            t,
                        )
                        .on_click(model_listener(
                            model,
                            |this, _, _, cx| {
                                let cur = this.ui_locale();
                                match platform::unregister_file_associations() {
                                    Ok(()) => {
                                        this.overlays.file_association_status =
                                            Some(platform::file_association_status());
                                        this.notify_ui(cx);
                                        this.show_toast(
                                            s_str::file_assoc_unregister_ok_toast(cur),
                                            cx,
                                        );
                                    }
                                    Err(err) => {
                                        this.overlays.file_association_status =
                                            Some(platform::file_association_status());
                                        this.notify_ui(cx);
                                        this.show_error_toast(
                                            s_str::file_assoc_unregister_err_toast(
                                                cur,
                                                err.message(cur),
                                            ),
                                            cx,
                                        );
                                    }
                                }
                            },
                        )),
                    )
                });

            vstack(8.)
                .w_full()
                .child(
                    hbetween(8.)
                        .w_full()
                        .flex_wrap()
                        .gap_y(px(4.))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(140.))
                                .text_size(t.text_md)
                                .text_color(t.text)
                                .child(s_str::file_assoc_win_row_title(loc)),
                        )
                        .child(badge_pill(badge_text, badge_accent, t, cx)),
                )
                .child(
                    div()
                        .text_size(t.text_sm)
                        .text_color(t.text_faint)
                        .child(desc),
                )
                .when_some(other_path, |d, p| {
                    let full_tip = p.clone();
                    d.child(
                        hstack(0.).w_full().child(
                            div()
                                .id("file-assoc-other-path")
                                .flex_1()
                                .min_w(px(0.))
                                .font_family(mono_font)
                                .text_size(t.text_xs)
                                .text_color(t.text_faint)
                                .line_clamp(1)
                                .text_ellipsis()
                                .tooltip(tip(full_tip, None))
                                .child(p),
                        ),
                    )
                })
                .child(actions)
                .into_any_element()
        }
        FileAssociationSupport::MacOs => vstack(8.)
            .w_full()
            .child(
                hbetween(8.)
                    .w_full()
                    .flex_wrap()
                    .gap_y(px(4.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(140.))
                            .text_size(t.text_md)
                            .text_color(t.text)
                            .child(s_str::file_assoc_macos_row_title(loc)),
                    )
                    .child(badge_pill(s_str::file_assoc_macos_badge(loc), false, t, cx)),
            )
            .child(
                div()
                    .text_size(t.text_sm)
                    .text_color(t.text_faint)
                    .child(s_str::file_assoc_macos_desc(loc, ext_count)),
            )
            .child(
                surface_card(4., t).child(
                    div()
                        .text_size(t.text_sm)
                        .text_color(t.text_muted)
                        .child(s_str::file_assoc_macos_guidance(loc)),
                ),
            )
            .into_any_element(),
    };

    vstack(10.)
        .w_full()
        .child(section_label(s_str::file_assoc_section_title(loc), t))
        .child(body)
        .into_any_element()
}
