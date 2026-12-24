//! File associations & default player section of the General -> Basic settings sub-tab.
//!
//! Renders platform-appropriate UI via `crate::platform` without OS-specific
//! `#[cfg]` branches in the UI layer.

use gpui::{
    AnyElement, App, Context, Entity, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
};
use iris_core::library::media_extensions;
use iris_core::locale::UiLocale;

use super::super::WindowShell;
use super::super::kit::{
    Button, ButtonSize, ButtonVariant, badge_pill, ellipsis_text, hbetween, hstack, section_label,
    surface_card, tip, vstack,
};
use super::super::strings::settings as s_str;
use super::super::views::model_listener;
use crate::platform::thumbnails::{self, Action, Status};
use crate::platform::{self, FileAssociationStatus, FileAssociationSupport};
use crate::theme::{SPACE_SM, SPACE_XS, ThemeFonts, ThemeTokens};

const TITLE_MIN_W: f32 = 140.;

fn handle_register_file_associations(this: &mut WindowShell, cx: &mut Context<WindowShell>) {
    let cur = this.ui_locale();
    let res = platform::register_file_associations();
    this.overlays.file_association_status = Some(platform::file_association_status());
    this.notify_ui(cx);
    if let Err(err) = res {
        this.show_error_toast(
            s_str::file_assoc_register_err_toast(cur, err.message(cur)),
            cx,
        );
        return;
    }
    match platform::open_default_apps_settings() {
        Ok(()) => this.show_toast(s_str::file_assoc_register_ok_toast(cur), cx),
        Err(err) => this.show_error_toast(
            s_str::file_assoc_open_default_err_toast(cur, err.message(cur)),
            cx,
        ),
    }
}

fn handle_unregister_file_associations(this: &mut WindowShell, cx: &mut Context<WindowShell>) {
    let cur = this.ui_locale();
    let res = platform::unregister_file_associations();
    this.overlays.file_association_status = Some(platform::file_association_status());
    this.notify_ui(cx);
    match res {
        Ok(()) => this.show_toast(s_str::file_assoc_unregister_ok_toast(cur), cx),
        Err(err) => this.show_error_toast(
            s_str::file_assoc_unregister_err_toast(cur, err.message(cur)),
            cx,
        ),
    }
}

fn render_windows_file_associations(
    model: &Entity<WindowShell>,
    status: Option<&FileAssociationStatus>,
    ext_count: usize,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let mono_font = ThemeFonts::of(cx).mono;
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

    let register_btn = Button::text(
        "file-assoc-register-btn",
        s_str::file_assoc_register_open_btn(loc),
        ButtonVariant::Primary,
        ButtonSize::Md,
        t,
    )
    .on_click(model_listener(model, |this, _, _, cx| {
        handle_register_file_associations(this, cx);
    }));

    let actions = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(SPACE_SM))
        .child(register_btn)
        .when(show_remove, |d| {
            d.child(
                Button::text(
                    "file-assoc-unregister-btn",
                    s_str::file_assoc_unregister_btn(loc),
                    ButtonVariant::Secondary,
                    ButtonSize::Md,
                    t,
                )
                .on_click(model_listener(model, |this, _, _, cx| {
                    handle_unregister_file_associations(this, cx);
                })),
            )
        });

    vstack(8.)
        .w_full()
        .child(
            hbetween(8.)
                .w_full()
                .flex_wrap()
                .gap_y(px(SPACE_XS))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(TITLE_MIN_W))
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
                    ellipsis_text(p)
                        .id("file-assoc-other-path")
                        .flex_1()
                        .font_family(mono_font)
                        .text_size(t.text_xs)
                        .text_color(t.text_faint)
                        .tooltip(tip(full_tip, None)),
                ),
            )
        })
        .child(actions)
        .into_any_element()
}

fn render_macos_file_associations(
    ext_count: usize,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    vstack(8.)
        .w_full()
        .child(
            hbetween(8.)
                .w_full()
                .flex_wrap()
                .gap_y(px(SPACE_XS))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(TITLE_MIN_W))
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
        .into_any_element()
}

pub(super) fn render_file_associations_section(
    model: &Entity<WindowShell>,
    status: Option<&FileAssociationStatus>,
    thumbnail_status: Option<Status>,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let ext_count = media_extensions().count();
    let body = match platform::file_association_support() {
        FileAssociationSupport::Windows => {
            render_windows_file_associations(model, status, ext_count, loc, t, cx)
        }
        FileAssociationSupport::MacOs => render_macos_file_associations(ext_count, loc, t, cx),
    };

    vstack(10.)
        .w_full()
        .child(section_label(s_str::file_assoc_section_title(loc), t))
        .child(body)
        .child(render_thumbnails(
            model,
            thumbnail_status.unwrap_or(Status::Working),
            loc,
            t,
            cx,
        ))
        .into_any_element()
}

impl WindowShell {
    pub(super) fn refresh_thumbnails(&mut self, cx: &mut Context<Self>) {
        if self.overlays.settings_tab == super::SettingsTab::General {
            self.update_thumbnails(Action::Check, cx);
        }
    }

    fn update_thumbnails(&mut self, action: Action, cx: &mut Context<Self>) {
        if self.overlays.thumbnail_status == Some(Status::Working) {
            return;
        }
        self.overlays.thumbnail_status = Some(Status::Working);
        self.notify_ui(cx);
        cx.spawn(async move |this, cx| {
            let status = cx
                .background_executor()
                .spawn(async move { thumbnails::run(action) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.overlays.thumbnail_status = Some(status);
                this.notify_ui(cx);
            });
        })
        .detach();
    }
}

fn render_thumbnails(
    model: &Entity<WindowShell>,
    status: Status,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let (badge, action) = match status {
        Status::Working => (s_str::thumb_working(loc), None),
        Status::Unavailable => (s_str::thumb_unavailable(loc), None),
        Status::Disabled { blocked: true } => (s_str::thumb_blocked(loc), None),
        Status::Disabled { blocked: false } => (s_str::thumb_off(loc), Some(Action::Enable)),
        Status::Enabled { partial: true } => (s_str::thumb_partial(loc), Some(Action::Disable)),
        Status::Enabled { partial: false } => (s_str::thumb_on(loc), Some(Action::Disable)),
        Status::Inactive => (s_str::thumb_inactive(loc), Some(Action::Disable)),
        Status::Other => (s_str::thumb_other(loc), None),
        Status::Failed => (s_str::thumb_failed(loc), Some(Action::Check)),
    };
    let prefer = matches!(
        status,
        Status::Disabled { blocked: true } | Status::Enabled { partial: true }
    );
    let desc = match (status, platform::file_association_support()) {
        (_, FileAssociationSupport::Windows) if prefer => s_str::thumb_prefer_desc(loc),
        (Status::Unavailable, FileAssociationSupport::Windows) => s_str::thumb_setup(loc),
        (Status::Unavailable, _) => s_str::thumb_bundle(loc),
        (Status::Other, _) => s_str::thumb_other_desc(loc),
        (Status::Inactive, _) => s_str::thumb_inactive_desc(loc),
        (_, FileAssociationSupport::Windows) => s_str::thumb_windows(loc),
        (_, FileAssociationSupport::MacOs) => s_str::thumb_mac(loc),
    };
    vstack(8.)
        .w_full()
        .child(
            hbetween(8.)
                .w_full()
                .flex_wrap()
                .child(section_label(s_str::thumb_title(loc), t))
                .child(badge_pill(
                    badge,
                    matches!(status, Status::Enabled { .. }),
                    t,
                    cx,
                )),
        )
        .child(
            div()
                .text_size(t.text_sm)
                .text_color(t.text_faint)
                .child(desc),
        )
        .children(
            action
                .into_iter()
                .chain(prefer.then_some(Action::Prefer))
                .map(|action| {
                    let label = match action {
                        Action::Enable => s_str::thumb_enable(loc),
                        Action::Prefer => s_str::thumb_prefer(loc),
                        Action::Disable => s_str::thumb_disable(loc),
                        Action::Check => s_str::thumb_retry(loc),
                    };
                    let id = if action == Action::Prefer {
                        "prefer-thumbnails"
                    } else {
                        "system-thumbnails"
                    };
                    hstack(0.).child(
                        Button::text(id, label, ButtonVariant::Secondary, ButtonSize::Md, t)
                            .on_click(model_listener(model, move |this, _, _, cx| {
                                this.update_thumbnails(action, cx);
                            })),
                    )
                }),
        )
        .into_any_element()
}
