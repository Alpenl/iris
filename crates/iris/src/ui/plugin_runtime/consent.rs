use super::super::{
    WindowShell,
    kit::{
        form::checkbox,
        modal::{ModalCallback, ModalShellSpec, modal_shell},
    },
    views::model_listener,
};
use crate::theme::ThemeTokens;
use gpui::{
    AnyElement, App, Context, Entity, IntoElement, ParentElement, PathPromptOptions, Styled,
    Window, div, px,
};
use iris_api::v2::NetworkDeclaration;
use iris_core::locale::UiLocale;
use std::{path::PathBuf, rc::Rc};

impl WindowShell {
    pub(in crate::ui) fn has_host_consent(&self) -> bool {
        self.plugins().has_host_consent()
    }

    pub(in crate::ui) fn review_plugin_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let out = self.app.review_plugin_package(path);
        self.apply_plugin_outcome(out, None, cx);
    }

    pub(in crate::ui) fn choose_plugin_package(&mut self, cx: &mut Context<Self>) {
        if self.has_host_consent() {
            return;
        }
        let loc = self.ui_locale();
        let request = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(loc.pick("选择 .irisplugin", "Select .irisplugin").into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = request.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update(cx, |this, cx| this.review_plugin_path(path, cx));
            }
        })
        .detach();
    }

    pub(in crate::ui) fn cancel_host_consent(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let had_focus_pending = self.plugins().modal().focus_pending();
        let out = self.app.cancel_host_consent();
        let focus_handled = self.plugins().modal().focus_pending();
        self.apply_plugin_outcome(out, Some(window), cx);
        if !had_focus_pending && !focus_handled {
            self.focus.focus(window);
        }
        self.notify_ui(cx);
    }

    pub(in crate::ui) fn approve_host_consent(&mut self, cx: &mut Context<Self>) {
        let out = self.app.approve_host_consent();
        self.apply_plugin_outcome(out, None, cx);
        self.notify_ui(cx);
    }
}

pub(in crate::ui) fn render_host_consent(
    model: &Entity<WindowShell>,
    window: &Window,
    cx: &App,
) -> Option<AnyElement> {
    let m = model.read(cx);
    if !m.has_host_consent() {
        return None;
    }
    let loc = m.ui_locale();
    // Authorization uses native colors, unaffected by a plugin's selected theme.
    let t = ThemeTokens::resolve_scaled("graphite", None, m.settings().ui_font_scale);
    let line = |text: String| div().text_size(t.text_md).text_color(t.text).child(text);
    let mut body = div().w_full().flex().flex_col().gap(px(10.));
    let title;
    if let Some(origin) = m.plugins().origin_summary() {
        title = loc.pick("Iris · 确认网络服务", "Iris · Confirm Network Service");
        let ips = origin
            .ips
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        body = body
            .child(line(format!(
                "{}{} ({})",
                loc.pick("插件：", "Plugin: "),
                origin.binding.manifest.name,
                origin.binding.installed.plugin_id
            )))
            .child(line(format!(
                "{}{}",
                loc.pick("服务地址：", "Origin: "),
                origin.origin
            )))
            .child(line(format!(
                "{}{ips}",
                loc.pick("固定连接地址：", "Pinned Addresses: "),
            )))
            .child(line(
                if origin.private {
                    loc.pick(
                        "这是私有或本机服务。授权只适用于此 Origin 与列出的地址，不授予整个内网访问。",
                        "This is a private or local network service. Consent applies only to this origin and listed addresses, not your entire LAN.",
                    )
                } else {
                    loc.pick(
                        "授权只适用于此 Origin 与列出的地址。地址变化后需要重新确认。",
                        "Consent applies only to this origin and listed addresses. Address changes require re-approval.",
                    )
                }
                .into(),
            ));
        if let Some(old) = &origin.previous {
            let prev_ips = old
                .ips
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            let prev_line = match loc {
                UiLocale::ZhHans => {
                    format!("原固定地址：{prev_ips}。重新确认将撤销旧授权和在途请求。")
                }
                UiLocale::En => format!(
                    "Previously pinned: {prev_ips}. Re-approving revokes the prior grant and in-flight requests."
                ),
            };
            body = body.child(line(prev_line));
        }
        if origin.plaintext {
            let origin_id = origin.id;
            body = body.child(checkbox(
                "host-origin-http-auth",
                m.plugins().insecure_auth(),
                loc.pick(
                    "允许向此 HTTP 服务发送凭据（传输未加密）",
                    "Allow sending credentials over unencrypted HTTP to this origin",
                ),
                t,
                model_listener(model, move |this, _, _, cx| {
                    if this.app.toggle_insecure_auth(origin_id) {
                        this.notify_ui(cx);
                    }
                }),
            ));
        }
    } else {
        let review = m.plugins().review_summary()?;
        title = loc.pick("Iris · 安装权限审核", "Iris · Review Plugin Permissions");
        body = body
            .child(line(format!(
                "{} · {} · v{}",
                review.manifest.name, review.manifest.id, review.manifest.version
            )))
            .child(line(format!(
                "{}{}",
                loc.pick("包摘要：", "Package Digest: "),
                review
                    .digest
                    .iter()
                    .map(|v| format!("{v:02x}"))
                    .collect::<String>()
            )));
        if let Some(gh) = &review.github {
            let tag_note = gh
                .release_tag
                .as_deref()
                .map(|t| match loc {
                    UiLocale::ZhHans => format!("（Release {t}）"),
                    UiLocale::En => format!(" (Release {t})"),
                })
                .unwrap_or_default();
            let mode_note = if gh.is_pinned() {
                loc.pick(" · 版本已锁定", " · Version pinned")
            } else {
                loc.pick(
                    " · 支持后续同源自动更新",
                    " · Eligible for same-repo updates",
                )
            };
            body = body.child(line(format!(
                "{}{}{tag_note}{mode_note}",
                loc.pick("安装来源：", "Source: "),
                gh.spec_label()
            )));
        }
        body = body.child(line(
            loc.pick(
                "安装将授予以下能力：",
                "Installing grants the following capabilities:",
            )
            .into(),
        ));
        for cap in &review.manifest.permissions {
            body = body.child(line(format!(
                "• {}",
                super::super::strings::chrome::capability_label(loc, *cap)
            )));
        }
        for rule in network_lines(loc, &review.manifest.network) {
            body = body.child(line(rule));
        }
        if let Some(previous) = &review.previous {
            let review_id = review.id;
            let replace_line = match loc {
                UiLocale::ZhHans => format!(
                    "将替换已安装的 {}。默认创建新的私有存储身份。",
                    previous.plugin_id
                ),
                UiLocale::En => format!(
                    "Replaces installed {}. Creates a new isolated storage identity by default.",
                    previous.plugin_id
                ),
            };
            body = body.child(line(replace_line)).child(checkbox(
                "host-plugin-keep-identity",
                m.plugins().keep_identity(),
                loc.pick(
                    "信任此更新继续使用原插件状态、凭据与已确认服务",
                    "Trust this update to keep existing plugin data, credentials, and approved origins",
                ),
                t,
                model_listener(model, move |this, _, _, cx| {
                    if this.app.toggle_keep_identity(review_id) {
                        this.notify_ui(cx);
                    }
                }),
            ));
        } else if let Some(archived) = &review.archived {
            let review_id = review.id;
            let prev_digest: String = archived
                .digest
                .iter()
                .take(8)
                .map(|v| format!("{v:02x}"))
                .collect();
            let archived_line = match loc {
                UiLocale::ZhHans => format!(
                    "检测到此前删除 {} 时保留的登录凭据与设置（原包摘要前缀：{prev_digest}…）。默认创建新的独立存储身份。",
                    archived.plugin_id
                ),
                UiLocale::En => format!(
                    "Found retained credentials & settings from previously removed {} (digest prefix: {prev_digest}…). Creates a new isolated identity by default.",
                    archived.plugin_id
                ),
            };
            body = body.child(line(archived_line)).child(checkbox(
                "host-plugin-keep-identity",
                m.plugins().keep_identity(),
                loc.pick(
                    "信任此插件包并恢复此前保留的登录信息与设置",
                    "Trust this package and restore retained credentials & settings",
                ),
                t,
                model_listener(model, move |this, _, _, cx| {
                    if this.app.toggle_keep_identity(review_id) {
                        this.notify_ui(cx);
                    }
                }),
            ));
        }
    }
    let busy = m
        .plugins()
        .active_consent_id()
        .is_some_and(|id| m.plugins().is_consent_busy(id));
    let cancel: ModalCallback<WindowShell> =
        Rc::new(|this, window, cx| this.cancel_host_consent(window, cx));
    let submit: ModalCallback<WindowShell> = Rc::new(|this, _, cx| this.approve_host_consent(cx));
    let viewport = window.viewport_size();
    let scrim_top = f32::from(m.modal_scrim_top(t));
    Some(modal_shell(
        model,
        ModalShellSpec::dialog(
            "host-plugin-consent",
            title,
            (f32::from(viewport.width) - 24.).clamp(0., 620.),
            (f32::from(viewport.height) - scrim_top - 24.).clamp(0., 620.),
            loc.pick("取消", "Cancel"),
            if busy {
                loc.pick("正在提交…", "Submitting…")
            } else {
                loc.pick("确认授权", "Approve")
            },
            body.into_any_element(),
            cancel,
            submit,
        )
        .with_submit_disabled(busy),
        t,
        cx,
    ))
}

fn network_lines(loc: UiLocale, network: &NetworkDeclaration) -> Vec<String> {
    let mut lines = Vec::new();
    if network.net_public {
        lines.push(match loc {
            UiLocale::ZhHans => format!(
                "任意公网访问；端口 {:?}。私网、回环和链路本地地址仍需单独确认。",
                network.public_ports
            ),
            UiLocale::En => format!(
                "Public internet access; ports {:?}. Private, loopback, and link-local addresses still require approval.",
                network.public_ports
            ),
        });
    }
    for rule in &network.net_hosts {
        lines.push(match loc {
            UiLocale::ZhHans => format!(
                "允许域名 {}；协议 {}；端口 {:?}",
                rule.host,
                rule.schemes.join(", "),
                rule.ports
            ),
            UiLocale::En => format!(
                "Allow host {}; schemes {}; ports {:?}",
                rule.host,
                rule.schemes.join(", "),
                rule.ports
            ),
        });
    }
    for rule in &network.tcp_targets {
        lines.push(match loc {
            UiLocale::ZhHans => format!("允许 TCP 目标 {}；端口 {:?}", rule.host, rule.ports),
            UiLocale::En => format!("Allow TCP target {}; ports {:?}", rule.host, rule.ports),
        });
    }
    lines
}
