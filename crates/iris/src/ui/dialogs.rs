//! Host built-in modal dialogs (`OpenUrl`, `SavePreset`, and `ConfirmUninstallPlugin`)
//! built on `kit::modal` and `kit::text_field`, plus Tab field cycling across modals.

use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Context, Div, Entity, IntoElement, ParentElement, Pixels, Rgba, SharedString,
    StatefulInteractiveElement, Styled, Window, div, px,
};
use iris_api::Widget;
use iris_core::preset::PresetCaptureScope;

use super::WindowShell;
use super::kit::form::{checkbox, chip_button};
use super::kit::modal::{ModalCallback, ModalShellSpec, modal_shell};
use super::kit::text_field::{
    FormEnterCallback, TextFieldKind, TextFieldSpec, TextInputState, render_text_field,
};
use super::state::BuiltinDialog;
use super::views::{DirtyRegions, model_listener};
use crate::theme::ThemeTokens;

fn confirm_regions(key: &str) -> DirtyRegions {
    if key == "clear-queue" || key.starts_with("rm-bm:") {
        DirtyRegions::sidebar_only()
    } else if key.starts_with("del-preset:") || key == "clear-progress" {
        DirtyRegions::settings_only()
    } else if key.starts_with("rm-src:") {
        DirtyRegions {
            sidebar: true,
            settings: true,
            ..DirtyRegions::NONE
        }
    } else {
        DirtyRegions {
            settings: true,
            viewport: true,
            ..DirtyRegions::NONE
        }
    }
}

impl WindowShell {
    pub(super) fn is_confirming(&self, key: &str) -> bool {
        self.overlays.is_confirming(key, Instant::now())
    }

    /// Two-click inline confirmation guard for destructive actions (3s auto-reset).
    pub(super) fn confirm_destructive(
        &mut self,
        key: impl Into<String>,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = key.into();
        let regions = confirm_regions(&key);
        let now = Instant::now();
        let ttl = Duration::from_secs(3);
        if self.overlays.confirm_or_arm(key.clone(), now, ttl) {
            self.notify_regions(regions, cx);
            return true;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(ttl).await;
            let _ = this.update(cx, |this, cx| {
                if this
                    .overlays
                    .pending_confirm
                    .as_ref()
                    .is_some_and(|(k, until)| k == &key && Instant::now() >= *until)
                {
                    this.overlays.pending_confirm = None;
                    this.notify_regions(regions, cx);
                }
            });
        })
        .detach();
        self.notify_regions(regions, cx);
        false
    }

    pub(super) fn form_value(&self, key: &str) -> &str {
        self.text_inputs
            .form_fields
            .get(key)
            .map_or("", TextInputState::text)
    }

    pub(super) fn set_form_value(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.text_inputs
            .form_fields
            .insert(key.into(), TextInputState::with_text(value));
    }

    pub(super) fn open_builtin_dialog(
        &mut self,
        dialog: BuiltinDialog,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_host_consent() || self.plugins().active_modal().is_some() {
            return;
        }
        match &dialog {
            BuiltinDialog::OpenUrl => {
                self.set_form_value("url", "");
                self.set_form_value("url-resolver", "auto");
                self.text_inputs.active_form_key = Some("url".into());
                self.text_inputs.form_focus.focus(window);
                self.overlays.open_dialog(dialog);
            }
            BuiltinDialog::InstallGithubPlugin => {
                self.set_form_value("github_plugin_spec", "");
                self.text_inputs.active_form_key = Some("github_plugin_spec".into());
                self.text_inputs.form_focus.focus(window);
                self.overlays.open_dialog_over_settings(dialog);
            }
            BuiltinDialog::SavePreset { .. } => {
                self.set_form_value("preset_name", "");
                self.set_form_value("preset_desc", "");
                self.text_inputs.active_form_key = Some("preset_name".into());
                self.text_inputs.form_focus.focus(window);
                self.overlays.open_dialog(dialog);
            }
            BuiltinDialog::ConfirmUninstallPlugin { .. } => {
                self.overlays.open_dialog_over_settings(dialog);
                self.text_inputs.active_form_key = None;
                self.focus.focus(window);
            }
        }
        self.notify_all(cx);
    }

    pub(super) fn cycle_form_field(
        &mut self,
        reverse: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keys: Vec<String> = if let Some((pid, modal)) = self.plugins().active_modal() {
            modal
                .widgets
                .iter()
                .filter_map(|w| match w {
                    Widget::Input { id, .. } => Some(format!("modal:{pid}:{}:{id}", modal.id)),
                    _ => None,
                })
                .collect()
        } else if matches!(self.overlays.dialog, Some(BuiltinDialog::SavePreset { .. })) {
            vec!["preset_name".into(), "preset_desc".into()]
        } else {
            Vec::new()
        };
        if keys.len() < 2 {
            return;
        }
        let cur = self
            .text_inputs
            .active_form_key
            .as_ref()
            .and_then(|k| keys.iter().position(|x| x == k))
            .unwrap_or(0);
        let delta: isize = if reverse { -1 } else { 1 };
        let next = (cur as isize + delta).rem_euclid(keys.len() as isize) as usize;
        self.text_inputs.active_form_key = Some(keys[next].clone());
        self.text_inputs.form_focus.focus(window);
        self.notify_root(cx);
    }

    pub(super) fn submit_builtin_dialog(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.overlays.dialog.clone() else {
            return;
        };
        match dialog {
            BuiltinDialog::OpenUrl => {
                let url = self.form_value("url").trim().to_string();
                if url.is_empty() {
                    self.overlays.dialog_error = Some("请输入网络流或媒体地址".into());
                    self.notify_root(cx);
                    return;
                }
                let resolver = self.form_value("url-resolver").to_owned();
                if !self.open_user_url(&url, &resolver, cx) {
                    return;
                }
                self.overlays.dialog = None;
                self.overlays.dialog_error = None;
                self.text_inputs.active_form_key = None;
                self.focus.focus(w);
                self.notify_root(cx);
            }
            BuiltinDialog::InstallGithubPlugin => {
                let spec = self.form_value("github_plugin_spec").trim().to_string();
                match self.app.install_plugin_from_github(&spec) {
                    Ok(out) => {
                        self.overlays.dialog = None;
                        self.overlays.dialog_error = None;
                        self.text_inputs.active_form_key = None;
                        self.focus.focus(w);
                        let regions =
                            self.apply_plugin_outcome(out, Some(w), cx)
                                .union(DirtyRegions {
                                    root: true,
                                    settings: self.overlays.settings_open,
                                    ..DirtyRegions::NONE
                                });
                        self.notify_regions(regions, cx);
                    }
                    Err(err) => {
                        self.overlays.dialog_error = Some(err.into());
                        self.notify_root(cx);
                    }
                }
            }
            BuiltinDialog::SavePreset { scope } => {
                let name = self.form_value("preset_name").to_string();
                let desc = self.form_value("preset_desc").to_string();
                self.overlays.dialog = None;
                self.overlays.dialog_error = None;
                self.text_inputs.active_form_key = None;
                self.focus.focus(w);
                self.notify_root(cx);
                self.save_current_as_preset(name, desc, scope, w, cx);
            }
            BuiltinDialog::ConfirmUninstallPlugin {
                plugin_id,
                keep_data,
                ..
            } => {
                self.overlays.dialog = None;
                self.overlays.dialog_error = None;
                self.text_inputs.active_form_key = None;
                self.focus.focus(w);
                self.notify_root(cx);
                self.uninstall_plugin(&plugin_id, keep_data, cx);
            }
        }
    }
}

/// Title, submit-button label and body of one built-in dialog.
type DialogParts = (&'static str, &'static str, AnyElement);

/// Shared render inputs for the built-in dialog bodies.
struct DialogCx<'a> {
    model: &'a Entity<WindowShell>,
    window: &'a Window,
    cx: &'a App,
    t: ThemeTokens,
    on_enter: FormEnterCallback<WindowShell>,
}

impl DialogCx<'_> {
    fn input(&self, id: &'static str, key: &'static str, placeholder: &'static str) -> AnyElement {
        render_text_field(
            self.model,
            TextFieldSpec {
                id: id.into(),
                kind: TextFieldKind::Form {
                    key: key.into(),
                    seed: None,
                    secret: false,
                    on_enter: Some(self.on_enter.clone()),
                },
                placeholder: placeholder.into(),
                height: px(30.),
                leading_icon: None,
                borderless: false,
            },
            Some(self.window),
            self.cx,
        )
    }

    fn open_url(&self) -> DialogParts {
        let t = self.t;
        let inp = self.input(
            "dlg-open-url",
            "url",
            "https://example.com/live/stream.m3u8 或 video.mp4",
        );
        let content = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(note(
                "支持 HTTP / HTTPS 视频、HLS (.m3u8)、音频与远程图片直链",
                t.text_sm,
                t.text_dim,
            ))
            .child(inp)
            .child(super::plugin_runtime::sources::render_url_resolver_choice(
                self.model, self.cx,
            ))
            .into_any_element();
        (
            super::strings::chrome::OPEN_STREAM_DIALOG_TITLE,
            "打开播放",
            content,
        )
    }

    fn install_github_plugin(&self, cur_val: &str) -> DialogParts {
        let t = self.t;
        let inp = self.input(
            "dlg-gh-plugin-spec",
            "github_plugin_spec",
            "Alpenl/iris-plugin-youtube 或 github:owner/repo#v0.0.2",
        );
        let presets = [
            ("Bilibili", "Alpenl/iris-plugin-bilibili"),
            ("YouTube", "Alpenl/iris-plugin-youtube"),
            ("百度网盘", "Alpenl/iris-plugin-baidupan"),
        ];
        let quick_row =
            div()
                .flex()
                .flex_wrap()
                .gap(px(6.))
                .children(presets.into_iter().enumerate().map(|(ix, (label, spec))| {
                    let active = cur_val.trim().eq_ignore_ascii_case(spec);
                    chip_button(("gh-preset", ix), format!("{label} ({spec})"), active, t).on_click(
                        model_listener(self.model, move |this, _, w, cx| {
                            this.set_form_value("github_plugin_spec", spec);
                            this.overlays.dialog_error = None;
                            this.text_inputs.active_form_key = Some("github_plugin_spec".into());
                            this.text_inputs.form_focus.focus(w);
                            this.notify_root(cx);
                        }),
                    )
                }));
        let content = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(note(
                "支持 npm 风格简写（owner/repo、github:owner/repo）、#tag 或 @tag 版本锁定，以及完整 GitHub 仓库/Release 链接。",
                t.text_sm,
                t.text_dim,
            ))
            .child(inp)
            .child(note("常用社区插件快捷填入：", t.text_xs, t.text_faint))
            .child(quick_row)
            .child(note(
                "将从仓库 GitHub Releases 下载预编译 .irisplugin 并强校验 SHA-256，首次安装需确认权限；未锁版本时后续自动更新并保留登录态。",
                t.text_xs,
                t.text_faint,
            ))
            .into_any_element();
        ("从 GitHub 安装插件", "拉取并审核", content)
    }

    fn save_preset(&self, scope: PresetCaptureScope) -> DialogParts {
        let t = self.t;
        let name_inp = self.input("dlg-preset-name", "preset_name", "例如：夜间审片工作区");
        let desc_inp = self.input("dlg-preset-desc", "preset_desc", "可选简短说明");
        let labeled = |label: &'static str, field: AnyElement| {
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(note(label, t.text_sm, t.text_muted))
                .child(field)
        };
        let content = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(labeled("预设名称", name_inp))
            .child(labeled("备注说明", desc_inp))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .pt(px(4.))
                    .child(note("包含配置范围", t.text_sm, t.text_dim))
                    .child(self.scope_checkbox(
                        "sp-layout",
                        scope,
                        scope.layout,
                        "界面布局与主题外观",
                        |s| s.layout = !s.layout,
                    ))
                    .child(self.scope_checkbox(
                        "sp-playback",
                        scope,
                        scope.playback,
                        "播放倍速、画面比例与播完动作",
                        |s| s.playback = !s.playback,
                    ))
                    .child(self.scope_checkbox(
                        "sp-plugins",
                        scope,
                        scope.plugins,
                        "当前插件启停组合",
                        |s| s.plugins = !s.plugins,
                    )),
            )
            .into_any_element();
        ("保存当前状态为工作区预设", "保存预设", content)
    }

    fn scope_checkbox(
        &self,
        id: &'static str,
        scope: PresetCaptureScope,
        checked: bool,
        label: &'static str,
        toggle: fn(&mut PresetCaptureScope),
    ) -> impl IntoElement {
        checkbox(
            id,
            checked,
            label,
            self.t,
            model_listener(self.model, move |this, _, _, cx| {
                let mut next = scope;
                toggle(&mut next);
                this.overlays.dialog = Some(BuiltinDialog::SavePreset { scope: next });
                this.notify_root(cx);
            }),
        )
    }

    fn confirm_uninstall(
        &self,
        plugin_id: String,
        plugin_name: String,
        keep_data: bool,
    ) -> DialogParts {
        let t = self.t;
        let pid_toggle = plugin_id.clone();
        let name_toggle = plugin_name.clone();
        let desc = if keep_data {
            "将立即停止并移除该插件包；登录凭据与偏好设置将保留在本地，重新安装插件包时可由你选择是否恢复。"
        } else {
            "将立即停止该插件并彻底清除其安装包、登录凭据、本地状态与网络授权记录。"
        };
        let content = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(note(
                format!("确定要删除插件「{plugin_name}」吗？"),
                t.text_md,
                t.text,
            ))
            .child(note(plugin_id, t.text_sm, t.text_muted).font_family(crate::theme::FONT_MONO))
            .child(checkbox(
                "uninstall-keep-data",
                keep_data,
                "保留登录凭据与偏好设置（供后续重装恢复）",
                t,
                model_listener(self.model, move |this, _, _, cx| {
                    this.overlays.dialog = Some(BuiltinDialog::ConfirmUninstallPlugin {
                        plugin_id: pid_toggle.clone(),
                        plugin_name: name_toggle.clone(),
                        keep_data: !keep_data,
                    });
                    this.notify_root(cx);
                }),
            ))
            .child(note(desc, t.text_sm, t.text_dim))
            .into_any_element();
        ("删除插件", "确认删除", content)
    }
}

/// One line of dialog copy at the given size and colour.
fn note(text: impl Into<SharedString>, size: Pixels, color: Rgba) -> Div {
    div().text_size(size).text_color(color).child(text.into())
}

pub(super) fn render_builtin_dialog(
    model: &Entity<WindowShell>,
    window: &Window,
    cx: &App,
) -> Option<AnyElement> {
    let m = model.read(cx);
    let dialog = m.overlays.dialog.clone()?;
    let dialog_error = m.overlays.dialog_error.clone();
    let t = ThemeTokens::of(cx);
    let vp = window.viewport_size();
    let modal_w = (f32::from(vp.width) - 32.).clamp(0., 460.);
    let max_h = (f32::from(vp.height) - 32.).clamp(0., 520.);

    let cancel_cb: ModalCallback<WindowShell> = Rc::new(|this, w, cx| {
        this.overlays.dialog = None;
        this.overlays.dialog_error = None;
        this.text_inputs.active_form_key = None;
        this.focus.focus(w);
        this.notify_root(cx);
    });

    let submit_cb: ModalCallback<WindowShell> = Rc::new(|this, w, cx| {
        this.submit_builtin_dialog(w, cx);
    });

    let dcx = DialogCx {
        model,
        window,
        cx,
        t,
        on_enter: submit_cb.clone(),
    };
    let (title, submit_label, body) = match dialog {
        BuiltinDialog::OpenUrl => dcx.open_url(),
        BuiltinDialog::InstallGithubPlugin => {
            dcx.install_github_plugin(m.form_value("github_plugin_spec"))
        }
        BuiltinDialog::SavePreset { scope } => dcx.save_preset(scope),
        BuiltinDialog::ConfirmUninstallPlugin {
            plugin_id,
            plugin_name,
            keep_data,
        } => dcx.confirm_uninstall(plugin_id, plugin_name, keep_data),
    };

    Some(modal_shell(
        model,
        ModalShellSpec::dialog(
            "builtin-dialog",
            title,
            modal_w,
            max_h,
            "取消",
            submit_label,
            body,
            cancel_cb,
            submit_cb,
        )
        .with_error(dialog_error),
        t,
    ))
}
