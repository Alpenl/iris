use super::super::{
    WindowShell,
    kit::{
        form::checkbox,
        hstack,
        modal::{ModalCallback, ModalShellSpec, trusted_modal_shell},
        section_label, surface_card, vstack,
    },
    views::model_listener,
};
use crate::theme::{ThemeFonts, ThemeTokens};
use gpui::{
    AnyElement, App, Context, Div, Entity, IntoElement, ParentElement, PathPromptOptions,
    SharedString, Styled, Window, div, px,
};
use iris_api::v2::NetworkDeclaration;
use iris_core::locale::UiLocale;
use std::{fmt::Write as _, path::PathBuf, rc::Rc};

impl WindowShell {
    pub(in crate::ui) fn has_host_consent(&self) -> bool {
        self.plugins().has_host_consent()
    }

    pub(in crate::ui) fn review_plugin_path(
        &mut self,
        path: PathBuf,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let out = self.app.review_plugin_package(path);
        self.apply_plugin_outcome(out, window, cx);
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
                let _ = this.update(cx, |this, cx| this.review_plugin_path(path, None, cx));
            }
        })
        .detach();
    }

    pub(in crate::ui) fn cancel_host_consent(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let out = self.app.cancel_host_consent();
        self.apply_plugin_outcome(out, Some(window), cx);
        self.wake_cursor(cx);
        self.notify_ui(cx);
    }

    pub(in crate::ui) fn approve_host_consent(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let out = self.app.approve_host_consent();
        self.apply_plugin_outcome(out, Some(window), cx);
        self.wake_cursor(cx);
        self.notify_ui(cx);
    }
}

struct ConsentBodyCtx<'a> {
    model: &'a Entity<WindowShell>,
    shell: &'a WindowShell,
    consent_id: iris_api::v2::Id,
    loc: UiLocale,
    tokens: ThemeTokens,
    mono_font: &'a SharedString,
    busy_reason: Option<SharedString>,
}

fn consent_line(text: String, t: ThemeTokens) -> Div {
    div()
        .w_full()
        .min_w(px(0.))
        .text_size(t.text_md)
        .text_color(t.text)
        .child(text)
}

fn consent_muted_line(text: String, t: ThemeTokens) -> Div {
    div()
        .w_full()
        .min_w(px(0.))
        .text_size(t.text_sm)
        .text_color(t.text_dim)
        .child(text)
}

fn render_origin_consent_body(
    ctx: &ConsentBodyCtx<'_>,
    origin: &iris_plugin_host::OriginSummary,
) -> (&'static str, Div) {
    let (loc, t, mono_font) = (ctx.loc, ctx.tokens, ctx.mono_font);
    let title = loc.pick("Iris · 确认网络服务", "Iris · Confirm Network Service");
    let ips = origin
        .ips
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    let identity_card = surface_card(8., t)
        .min_w(px(0.))
        .child(meta_field(
            loc.pick("插件", "Plugin"),
            format!(
                "{} ({})",
                origin.binding.manifest.name, origin.binding.installed.plugin_id
            ),
            false,
            t,
            mono_font,
        ))
        .child(meta_field(
            loc.pick("服务地址", "Origin"),
            origin.origin.clone(),
            true,
            t,
            mono_font,
        ))
        .child(meta_field(
            loc.pick("固定连接地址", "Pinned Addresses"),
            ips,
            true,
            t,
            mono_font,
        ));
    let mut body = div()
        .w_full()
        .min_w(px(0.))
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(identity_card)
        .child(consent_muted_line(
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
            t,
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
        body = body.child(
            surface_card(4., t)
                .min_w(px(0.))
                .border_color(t.accent)
                .child(section_label(loc.pick("地址变更提醒", "Address Change"), t))
                .child(consent_line(prev_line, t)),
        );
    }
    if origin.plaintext {
        let consent_id = ctx.consent_id;
        body = body.child(
            surface_card(6., t)
                .min_w(px(0.))
                .border_color(t.danger)
                .child(
                    div()
                        .text_size(t.text_xs)
                        .text_color(t.danger)
                        .child(loc.pick("明文传输警告", "Unencrypted HTTP Warning")),
                )
                .child(checkbox(
                    "host-origin-http-auth",
                    ctx.shell.plugins().insecure_auth(),
                    loc.pick(
                        "允许向此 HTTP 服务发送凭据（传输未加密）",
                        "Allow sending credentials over unencrypted HTTP to this origin",
                    ),
                    t,
                    ctx.busy_reason.clone(),
                    model_listener(ctx.model, move |this, &next, _, cx| {
                        if this.plugins().active_consent_id() == Some(consent_id)
                            && this.plugins().insecure_auth() != next
                            && this.app.plugins_mut().toggle_insecure_auth(consent_id)
                        {
                            this.notify_ui(cx);
                        }
                    }),
                )),
        );
    }
    (title, body)
}

fn render_identity_inheritance_card(
    ctx: &ConsentBodyCtx<'_>,
    review: &iris_plugin_host::ReviewSummary,
) -> Option<Div> {
    let (loc, t, mono_font, consent_id) = (ctx.loc, ctx.tokens, ctx.mono_font, ctx.consent_id);
    let keep_identity = |label: &'static str| {
        checkbox(
            "host-plugin-keep-identity",
            ctx.shell.plugins().keep_identity(),
            label,
            t,
            ctx.busy_reason.clone(),
            model_listener(ctx.model, move |this, &next, _, cx| {
                if this.plugins().active_consent_id() == Some(consent_id)
                    && this.plugins().keep_identity() != next
                    && this.app.plugins_mut().toggle_keep_identity(consent_id)
                {
                    this.notify_ui(cx);
                }
            }),
        )
    };
    if let Some(previous) = &review.previous {
        if review.bundled_upgrade {
            return Some(surface_card(6., t).child(consent_muted_line(
                loc.pick(
                    "官方内嵌插件将原地升级，保留已有设置、凭据和已确认的服务。",
                    "This bundled plugin update keeps existing settings, credentials, and approved services.",
                ).to_owned(), t,
            )));
        }
        let replace_line = match loc {
            UiLocale::ZhHans => format!(
                "将替换已安装的 {}。取消勾选会删除原有数据和凭据。",
                previous.plugin_id
            ),
            UiLocale::En => format!(
                "Replaces installed {}. Leaving the box unchecked removes existing data and credentials.",
                previous.plugin_id
            ),
        };
        let source_transition = match (&previous.github, &review.github) {
            (Some(prev_gh), Some(next_gh))
                if !prev_gh.owner.eq_ignore_ascii_case(&next_gh.owner)
                    || !prev_gh.repo.eq_ignore_ascii_case(&next_gh.repo) =>
            {
                Some(match loc {
                    UiLocale::ZhHans => format!(
                        "来源迁移：{} -> {}",
                        prev_gh.spec_label(),
                        next_gh.spec_label()
                    ),
                    UiLocale::En => format!(
                        "Source migration: {} -> {}",
                        prev_gh.spec_label(),
                        next_gh.spec_label()
                    ),
                })
            }
            _ => None,
        };
        let mut replace_card = surface_card(6., t)
            .min_w(px(0.))
            .border_color(t.accent)
            .child(section_label(
                loc.pick("替换与身份继承", "Replacement & Identity"),
                t,
            ))
            .child(consent_muted_line(replace_line, t));
        if let Some(transition) = source_transition {
            replace_card = replace_card.child(
                div()
                    .w_full()
                    .min_w(px(0.))
                    .font_family(mono_font.clone())
                    .text_size(t.text_xs)
                    .text_color(t.text)
                    .child(transition),
            );
        }
        return Some(replace_card.child(keep_identity(loc.pick(
            "信任此更新继续使用原插件状态、凭据与已确认服务",
            "Trust this update to keep existing plugin data, credentials, and approved origins",
        ))));
    }
    let archived = review.archived.as_ref()?;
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
    Some(
        surface_card(6., t)
            .min_w(px(0.))
            .border_color(t.accent)
            .child(section_label(
                loc.pick("保留凭据恢复", "Retained Data Recovery"),
                t,
            ))
            .child(consent_muted_line(archived_line, t))
            .child(keep_identity(loc.pick(
                "信任此插件包并恢复此前保留的登录信息与设置",
                "Trust this package and restore retained credentials & settings",
            ))),
    )
}

fn render_package_review_body(
    ctx: &ConsentBodyCtx<'_>,
    review: &iris_plugin_host::ReviewSummary,
) -> (&'static str, Div) {
    let (loc, t, mono_font) = (ctx.loc, ctx.tokens, ctx.mono_font);
    let title = loc.pick("Iris · 安装权限审核", "Iris · Review Plugin Permissions");
    let mut identity_card = surface_card(8., t)
        .min_w(px(0.))
        .child(meta_field(
            loc.pick("插件信息", "Plugin"),
            format!(
                "{} · {} · v{}",
                review.manifest.name, review.manifest.id, review.manifest.version
            ),
            false,
            t,
            mono_font,
        ))
        .child(meta_field(
            loc.pick("包摘要 (SHA-256)", "Package Digest (SHA-256)"),
            format_digest_chunks(&review.digest),
            true,
            t,
            mono_font,
        ));
    if let Some(gh) = &review.github {
        let tag_note = gh
            .release_tag
            .as_deref()
            .map(|tag| match loc {
                UiLocale::ZhHans => format!("（Release {tag}）"),
                UiLocale::En => format!(" (Release {tag})"),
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
        identity_card = identity_card.child(meta_field(
            loc.pick("安装来源", "Source"),
            format!("{}{tag_note}{mode_note}", gh.spec_label()),
            false,
            t,
            mono_font,
        ));
    }

    let mut caps_box = vstack(4.).w_full().min_w(px(0.)).child(section_label(
        if review.manifest.permissions.is_empty() {
            loc.pick(
                "此插件未申请额外权限",
                "No additional permissions requested",
            )
        } else {
            loc.pick("安装将授予以下能力", "Capabilities granted on install")
        },
        t,
    ));
    for cap in &review.manifest.permissions {
        caps_box = caps_box.child(consent_line(
            format!(
                "• {}",
                super::super::strings::chrome::capability_label(loc, *cap)
            ),
            t,
        ));
    }

    for panel in &review.manifest.dock_panels {
        caps_box = caps_box.child(consent_line(
            format!("  {} · {}", loc.pick("面板", "Panel"), panel.title),
            t,
        ));
    }
    let mut body = div()
        .w_full()
        .min_w(px(0.))
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(identity_card)
        .child(caps_box);

    if review.previous.is_none() && !review.manifest.dependencies.is_empty() {
        let mut optional = surface_card(6., t).child(consent_line(
            loc.pick(
                "可选功能与依赖（配套插件需单独审核）",
                "Optional features and dependencies (review companion plugins separately)",
            )
            .to_owned(),
            t,
        ));
        for (idx, dep) in review.manifest.dependencies.iter().enumerate() {
            let label = crate::ui::strings::settings::workspace::plugin_dependency_label(loc, dep);
            let info = ctx.shell.plugins().list().iter().find(|i| i.id == dep.id);
            let state = iris_app::dependency_status(dep, info);
            let action = match state {
                iris_app::DependencyStatus::Missing if dep.github_spec.is_some() => {
                    Some(loc.pick("安装", "Install"))
                }
                iris_app::DependencyStatus::Outdated { pinned: false }
                    if dep.github_spec.is_some() =>
                {
                    Some(loc.pick("更新", "Update"))
                }
                iris_app::DependencyStatus::Disabled => Some(loc.pick("启用", "Enable")),
                _ => None,
            };
            if let Some(action) = action {
                let id = dep.id.clone();
                let consent_id = ctx.consent_id;
                optional = optional.child(checkbox(
                    ("dependency", idx),
                    ctx.shell.plugins().dependency_selected(&id),
                    format!("{action} · {label}"),
                    t,
                    ctx.busy_reason.clone(),
                    model_listener(ctx.model, move |this, &next, _, cx| {
                        this.app
                            .plugins_mut()
                            .select_dependency(consent_id, &id, next);
                        this.notify_ui(cx)
                    }),
                ));
            } else {
                let status =
                    crate::ui::strings::settings::workspace::plugin_dependency_status(loc, state);
                optional = optional.child(consent_muted_line(format!("{label} · {status}"), t));
            }
        }
        body = body.child(optional);
    }
    let net_rules = network_lines(loc, &review.manifest.network);
    if !net_rules.is_empty() {
        let mut net_box = vstack(4.)
            .w_full()
            .min_w(px(0.))
            .pt(px(6.))
            .border_t_1()
            .border_color(t.line)
            .child(section_label(loc.pick("网络访问范围", "Network Access"), t));
        for rule in net_rules {
            net_box = net_box.child(consent_line(format!("• {rule}"), t));
        }
        body = body.child(net_box);
    }

    if !review.manifest.local_files.is_empty() {
        let mut files_box = vstack(4.)
            .w_full()
            .min_w(px(0.))
            .pt(px(6.))
            .border_t_1()
            .border_color(t.line)
            .child(section_label(
                loc.pick(
                    "会读取的本机文件（只读）",
                    "Local Files It Reads (Read-Only)",
                ),
                t,
            ));
        for path in &review.manifest.local_files {
            files_box = files_box.child(consent_line(format!("• {path}"), t));
        }
        body = body.child(files_box);
    }

    if let Some(preset) = &review.manifest.preset {
        let summary = match preset
            .description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(desc) => format!("• {} — {desc}", preset.name),
            None => format!("• {}", preset.name),
        };
        body = body.child(
            vstack(4.)
                .w_full()
                .min_w(px(0.))
                .pt(px(6.))
                .border_t_1()
                .border_color(t.line)
                .child(section_label(
                    super::super::strings::presets::consent_presets_heading(loc),
                    t,
                ))
                .child(consent_line(summary, t)),
        );
    }

    if let Some(card) = render_identity_inheritance_card(ctx, review) {
        body = body.child(card);
    }
    (title, body)
}

pub(in crate::ui) fn render_host_consent(
    model: &Entity<WindowShell>,
    window: &Window,
    cx: &App,
) -> Option<AnyElement> {
    let m = model.read(cx);
    let consent_id = m.plugins().active_consent_id()?;
    let busy = m.plugins().is_consent_busy(consent_id);
    let loc = m.ui_locale();
    let submitting = loc.pick("正在提交…", "Submitting…");
    // Authorization uses native colors and built-in fonts, unaffected by plugin themes/fonts.
    let t = ThemeTokens::resolve_scaled("graphite", None, m.settings().ui_size);
    let mono_font = ThemeFonts::builtin().mono;
    let body_ctx = ConsentBodyCtx {
        model,
        shell: m,
        consent_id,
        loc,
        tokens: t,
        mono_font: &mono_font,
        busy_reason: busy.then(|| submitting.into()),
    };
    let (title, body) = if let Some(origin) = m.plugins().origin_summary() {
        render_origin_consent_body(&body_ctx, origin)
    } else {
        let review = m.plugins().review_summary()?;
        render_package_review_body(&body_ctx, review)
    };
    let cancel: ModalCallback<WindowShell> =
        Rc::new(|this, window, cx| this.cancel_host_consent(window, cx));
    let submit: ModalCallback<WindowShell> =
        Rc::new(|this, window, cx| this.approve_host_consent(window, cx));
    let viewport = window.viewport_size();
    let scrim_top_px = m.modal_scrim_top(ThemeTokens::of(cx));
    let scrim_top = f32::from(scrim_top_px);
    Some(trusted_modal_shell(
        model,
        ModalShellSpec::dialog(
            "host-plugin-consent",
            title,
            scrim_top_px,
            (f32::from(viewport.width) - 24.).clamp(0., 620.),
            (f32::from(viewport.height) - scrim_top - 24.).clamp(0., 620.),
            loc.pick("取消", "Cancel"),
            if busy {
                submitting
            } else {
                loc.pick("确认授权", "Approve")
            },
            body.into_any_element(),
            cancel,
            submit,
        )
        .with_submit_busy(busy),
        t,
        cx,
    ))
}

fn format_ports(loc: UiLocale, ports: &[u16]) -> String {
    if ports.is_empty() {
        loc.pick("默认", "Default").to_string()
    } else {
        ports
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// Shared labeled metadata row for host-trusted security & consent modals.
pub(in crate::ui) fn meta_field(
    label: &'static str,
    value: String,
    mono: bool,
    t: ThemeTokens,
    mono_font: &SharedString,
) -> Div {
    let mut val_div = div()
        .flex_1()
        .min_w(px(0.))
        .text_size(if mono { t.text_sm } else { t.text_md })
        .text_color(t.text)
        .child(value);
    if mono {
        val_div = val_div.font_family(mono_font.clone());
    }
    vstack(2.)
        .w_full()
        .min_w(px(0.))
        .child(
            div()
                .text_size(t.text_xs)
                .text_color(t.text_dim)
                .child(label),
        )
        .child(hstack(0.).w_full().min_w(px(0.)).child(val_div))
}

pub(in crate::ui) fn format_digest_chunks(digest: &[u8]) -> String {
    let mut out = String::with_capacity(digest.len() * 2 + digest.len() / 4);
    for (i, byte) in digest.iter().enumerate() {
        if i > 0 && i.is_multiple_of(4) {
            out.push(' ');
        }
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn network_lines(loc: UiLocale, network: &NetworkDeclaration) -> Vec<String> {
    let mut lines = Vec::new();
    if network.net_public {
        let ports = format_ports(loc, &network.public_ports);
        lines.push(match loc {
            UiLocale::ZhHans => format!(
                "任意公网访问 · 端口：{ports}（私网、回环和链路本地地址仍需单独确认）"
            ),
            UiLocale::En => format!(
                "Public internet · Ports: {ports} (private, loopback, and link-local addresses still require approval)"
            ),
        });
    }
    for rule in &network.net_hosts {
        let ports = format_ports(loc, &rule.ports);
        lines.push(match loc {
            UiLocale::ZhHans => format!(
                "允许域名 {} · 协议：{} · 端口：{ports}",
                rule.host,
                rule.schemes.join(", "),
            ),
            UiLocale::En => format!(
                "Allow host {} · Schemes: {} · Ports: {ports}",
                rule.host,
                rule.schemes.join(", "),
            ),
        });
    }
    for rule in &network.tcp_targets {
        let ports = format_ports(loc, &rule.ports);
        lines.push(match loc {
            UiLocale::ZhHans => format!("允许 TCP 目标 {} · 端口：{ports}", rule.host),
            UiLocale::En => format!("Allow TCP target {} · Ports: {ports}", rule.host),
        });
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::{format_digest_chunks, format_ports, network_lines};
    use iris_api::v2::{HostRule, NetworkDeclaration};
    use iris_core::locale::UiLocale;

    #[test]
    fn consent_formats_ports_and_digest_chunks_for_readability() {
        assert_eq!(format_ports(UiLocale::ZhHans, &[]), "默认");
        assert_eq!(format_ports(UiLocale::En, &[]), "Default");
        assert_eq!(format_ports(UiLocale::En, &[443]), "443");
        assert_eq!(format_ports(UiLocale::En, &[80, 443]), "80, 443");

        let digest: [u8; 32] = std::array::from_fn(|i| i as u8);
        let chunked = format_digest_chunks(&digest);
        let groups: Vec<&str> = chunked.split(' ').collect();
        assert_eq!(groups.len(), 8);
        assert!(groups.iter().all(|g| g.len() == 8));
        assert_eq!(groups[0], "00010203");
        assert_eq!(groups[7], "1c1d1e1f");

        let decl = NetworkDeclaration {
            net_public: true,
            public_ports: vec![443],
            net_hosts: vec![HostRule {
                host: "dav.example.com".into(),
                schemes: vec!["https".into()],
                ports: vec![],
            }],
            tcp_targets: vec![HostRule {
                host: "198.51.100.1".into(),
                schemes: vec![],
                ports: vec![8080, 8443],
            }],
        };
        let en = network_lines(UiLocale::En, &decl);
        assert_eq!(en.len(), 3);
        assert!(en[0].contains("Ports: 443") && !en[0].contains("[443]"));
        assert!(en[1].contains("Ports: Default") && !en[1].contains("[]"));
        assert!(en[2].contains("Ports: 8080, 8443") && !en[2].contains("[8080"));
    }
}
