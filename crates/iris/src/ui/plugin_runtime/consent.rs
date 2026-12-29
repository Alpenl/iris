mod permissions;

use super::super::{
    WindowShell,
    kit::{
        Button,
        form::{setting_row, toggle},
        hstack,
        modal::{ModalCallback, ModalShellSpec, trusted_modal_shell},
        section_label, stable_element_id, stable_ui_hash, vstack,
    },
    views::model_listener,
};
use super::transfer::CompanionAction;
use crate::theme::{ThemeFonts, ThemeTokens};
use crate::ui::kit::text_label;
use gpui::{
    AnyElement, App, Context, Div, Entity, IntoElement, ParentElement, PathPromptOptions,
    SharedString, Styled, Window, div, px,
};
use iris_api::v2::Id;
use iris_core::locale::UiLocale;
use iris_plugin_host::{OriginSummary, ReviewSummary};
use permissions::{Permissions, Row};
use std::{fmt::Write as _, path::PathBuf, rc::Rc};

impl WindowShell {
    pub(in crate::ui) fn has_host_consent(&self) -> bool {
        self.plugins().has_host_consent() || self.plugin_ui.transfer.is_some()
    }

    pub(in crate::ui) fn consent_deletes_data(&self) -> bool {
        let plugins = self.plugins();
        plugins.origin_summary().is_none()
            && !plugins.keep_identity()
            && plugins
                .review_summary()
                .is_some_and(|r| r.previous.is_some() || r.archived.is_some())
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
        if !self.plugins().has_host_consent() {
            self.resolve_transfer(false, window, cx);
            return;
        }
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
        if !self.plugins().has_host_consent() {
            self.resolve_transfer(true, window, cx);
            return;
        }
        if !self.is_player_window(window) {
            return;
        }
        let out = self.app.approve_host_consent();
        self.apply_plugin_outcome(out, Some(window), cx);
        self.wake_cursor(cx);
        self.notify_ui(cx);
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
        .child(text_label(label, t.text_xs, t.text_dim))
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

/// Keyboard and submit actions belong to the exact choices the player painted.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(in crate::ui) enum ConsentInput {
    Origin {
        id: Id,
        insecure: bool,
        busy: bool,
    },
    Package {
        id: Id,
        inherit: bool,
        companions: Vec<(Option<CompanionAction>, bool)>,
        busy: bool,
    },
    Transfer(u64),
}

impl WindowShell {
    pub(in crate::ui) fn consent_input(&self) -> Option<ConsentInput> {
        let plugins = self.plugins();
        if let Some(origin) = plugins.origin_summary() {
            return Some(ConsentInput::Origin {
                id: origin.id,
                insecure: plugins.insecure_auth(),
                busy: plugins.is_consent_busy(origin.id),
            });
        }
        if let Some(review) = plugins.review_summary() {
            return Some(ConsentInput::Package {
                id: review.id,
                inherit: plugins.keep_identity(),
                companions: review
                    .manifest
                    .dependencies
                    .iter()
                    .map(|dep| {
                        (
                            CompanionAction::current(plugins, dep),
                            plugins.dependency_selected(&dep.id),
                        )
                    })
                    .collect(),
                busy: plugins.is_consent_busy(review.id),
            });
        }
        self.plugin_ui
            .transfer
            .as_ref()
            .map(|_| ConsentInput::Transfer(self.plugin_ui.transfer_session))
    }
}

#[derive(Default)]
pub(super) struct Disclosures {
    permissions: Option<Id>,
    checksum: Option<Id>,
}

struct ConsentBodyCtx<'a> {
    model: &'a Entity<WindowShell>,
    shell: &'a WindowShell,
    id: Id,
    loc: UiLocale,
    t: ThemeTokens,
    busy: Option<SharedString>,
}

fn line(text: impl Into<SharedString>, t: ThemeTokens) -> Div {
    text_label(text.into(), t.text_md, t.text)
        .min_w_0()
        .w_full()
}

fn subtle(text: impl Into<SharedString>, t: ThemeTokens) -> Div {
    text_label(text.into(), t.text_sm, t.text_dim)
        .min_w_0()
        .w_full()
}

impl ConsentBodyCtx<'_> {
    fn disclosure(
        &self,
        key: &'static str,
        label: String,
        field: fn(&mut Disclosures) -> &mut Option<Id>,
        open: bool,
        contents: impl FnOnce() -> Div,
    ) -> Div {
        let (id, t, loc) = (self.id, self.t, self.loc);
        let verb = if open {
            loc.pick("收起", "Collapse")
        } else {
            loc.pick("展开", "Expand")
        };
        let button = Button::ghost(key, t)
            .aria_label(format!("{verb} · {label}"))
            .aria_expanded(open)
            .text_size(t.text_sm)
            .child(format!("{}  {label}", if open { "⌄" } else { "›" }))
            .on_click(model_listener(self.model, move |this, _, _, cx| {
                if this.plugins().active_consent_id() == Some(id) {
                    let slot = field(&mut this.plugin_ui.disclosures);
                    *slot = (!open).then_some(id);
                    this.notify_ui(cx);
                }
            }));
        vstack(6.)
            .w_full()
            .items_start()
            .child(button)
            .children(open.then(contents))
    }

    fn origin(&self, origin: &OriginSummary) -> (String, Div, &'static str) {
        let (id, loc, t) = (self.id, self.loc, self.t);
        let name = &origin.binding.manifest.name;
        let address = &origin.origin;
        let ips = |ips: &[std::net::IpAddr]| {
            ips.iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        };
        let current = ips(&origin.ips);
        let mut body = vstack(10.).w_full().min_w_0().child(subtle(
            format!("{} · {address}", origin.binding.installed.plugin_id),
            t,
        ));
        let (title, action) = if let Some(old) = &origin.previous {
            let prior = ips(&old.ips);
            let warning = if old.ips == origin.ips {
                loc.pick(
                    "重新允许会撤销原授权和正在进行的请求。",
                    "Approving again revokes the previous grant and ongoing requests.",
                )
            } else {
                loc.pick("服务地址变了。如果你没改过，先别允许。重新允许会撤销原授权和正在进行的请求。",
                    "The address changed. If this was unexpected, cancel. Approving again revokes the previous grant and ongoing requests.")
            };
            body = body
                .child(line(warning, t).text_color(t.danger))
                .child(subtle(format!("{prior} → {current}"), t));
            (
                match loc {
                    UiLocale::ZhHans => format!("重新允许「{name}」连接 {address}"),
                    UiLocale::En => format!("Allow {name} to reconnect to {address}"),
                },
                loc.pick("重新允许", "Allow again"),
            )
        } else {
            body = body.child(subtle(current, t));
            (
                match loc {
                    UiLocale::ZhHans => format!("让「{name}」连接 {address}"),
                    UiLocale::En => format!("Allow {name} to connect to {address}"),
                },
                loc.pick("允许", "Allow"),
            )
        };
        let scope = if origin.private {
            loc.pick(
                "本次只允许连接这个服务和列出的地址，不包括内网其他设备。",
                "This approval covers this service at the listed addresses only. Other local devices are excluded.",
            )
        } else {
            loc.pick(
                "本次只允许连接这个服务和列出的地址。地址变化后要重新确认。",
                "This approval covers this service at the listed addresses only. Address changes require confirmation.",
            )
        };
        body = body.child(line(scope, t));
        if origin.plaintext {
            let title = loc.pick(
                "允许不加密地发送密码等凭据",
                "Allow unencrypted passwords and other credentials",
            );
            let risk = loc.pick(
                "同一网络里的人可能看到。关闭时不能用明文凭据登录。",
                "Others on this network could read them. Leave off to block sign-in with unencrypted credentials.",
            );
            let control = toggle(
                "host-origin-http-auth",
                self.shell.plugins().insecure_auth(),
                t,
                self.busy.clone(),
                model_listener(self.model, move |this, &next, _, cx| {
                    if this.plugins().active_consent_id() == Some(id)
                        && this.plugins().insecure_auth() != next
                        && this.app.plugins_mut().toggle_insecure_auth(id)
                    {
                        this.notify_ui(cx);
                    }
                }),
            );
            body = body.child(setting_row(title, risk, control, t));
        }
        (title, body, action)
    }

    fn identity(&self, review: &ReviewSummary) -> Option<Div> {
        let (loc, t, id) = (self.loc, self.t, self.id);
        if review.bundled_upgrade {
            return Some(subtle(
                loc.pick(
                    "内置插件更新后会保留登录信息、设置和已允许的服务。",
                    "This bundled update keeps sign-ins, settings and approved services.",
                ),
                t,
            ));
        }
        let keep = self.shell.plugins().keep_identity();
        let mut body = vstack(8.)
            .w_full()
            .min_w_0()
            .pt(px(10.))
            .border_t_1()
            .border_color(t.line);
        let (title, hint) = if let Some(old) = &review.previous {
            let before = old.github.as_deref();
            let after = review.github.as_ref();
            let same_repo = before.zip(after).is_some_and(|(a, b)| {
                a.owner.eq_ignore_ascii_case(&b.owner) && a.repo.eq_ignore_ascii_case(&b.repo)
            });
            if !same_repo {
                let old_source = before
                    .map(|s| s.spec_label())
                    .unwrap_or_else(|| loc.pick("本地安装包", "Local package").to_owned());
                let new_source = after
                    .map(|s| s.spec_label())
                    .unwrap_or_else(|| loc.pick("本地安装包", "Local package").to_owned());
                let warning = if before.is_none() && after.is_none() {
                    loc.pick(
                        "无法核实两个本地安装包是否来自同一发布者。",
                        "Iris cannot verify that both local packages have the same publisher.",
                    )
                } else {
                    loc.pick(
                        "安装来源变了。只有信任新来源时才保留原数据。",
                        "The source changed. Keep previous data only if you trust the new source.",
                    )
                };
                body = body
                    .child(line(warning, t).text_color(t.accent))
                    .child(subtle(
                        format!("{} · {old_source} → {new_source}", old.plugin_id),
                        t,
                    ));
            }
            (
                loc.pick(
                    "接着用原来的登录和设置",
                    "Keep previous sign-ins and settings",
                ),
                loc.pick(
                    "打开后，新版插件也能使用原有数据、凭据和已允许的服务。",
                    "If enabled, the update can use existing data, credentials and approved services.",
                ),
            )
        } else {
            let archived = review.archived.as_ref()?;
            let digest = iris_core::text::hex_encode(&archived.digest[..8]);
            body = body.child(subtle(
                format!(
                    "{} · {} · {digest}…",
                    loc.pick("上次卸载时保留的数据", "Data kept at uninstall"),
                    archived.plugin_id
                ),
                t,
            ));
            (
                loc.pick("恢复上次的登录和设置", "Restore previous sign-ins and settings"),
                loc.pick(
                    "只有信任这个安装包时才打开。它也能使用保留的凭据和已允许的服务。",
                    "Only enable this for a trusted package. It can use retained credentials and approved services.",
                ),
            )
        };
        if !keep {
            body = body.child(
                line(
                    loc.pick(
                        "原来的登录信息和插件数据会被删除，不能恢复。",
                        "Previous sign-ins and plugin data will be permanently deleted.",
                    ),
                    t,
                )
                .text_color(t.danger),
            );
        }
        Some(body.child(setting_row(
            title,
            hint,
            toggle(
                "host-plugin-keep-identity",
                keep,
                t,
                self.busy.clone(),
                model_listener(self.model, move |this, &next, _, cx| {
                    if this.plugins().active_consent_id() == Some(id)
                        && this.plugins().keep_identity() != next
                        && this.app.plugins_mut().toggle_keep_identity(id)
                    {
                        this.notify_ui(cx);
                    }
                }),
            ),
            t,
        )))
    }

    fn companions(&self, review: &ReviewSummary, mut body: Div) -> Div {
        use crate::ui::strings::settings::workspace;
        let (id, loc, t) = (self.id, self.loc, self.t);
        let plugins = self.shell.plugins();
        for dep in &review.manifest.dependencies {
            let description = workspace::plugin_dependency_label(loc, dep);
            let Some(action) =
                CompanionAction::current(plugins, dep).filter(|_| review.previous.is_none())
            else {
                let info = plugins.list().iter().find(|p| p.id == dep.id);
                let state = iris_app::dependency_status(dep, info);
                let status = workspace::plugin_dependency_status(loc, state);
                body = body.child(subtle(format!("{description} · {status}"), t));
                continue;
            };
            let pid = dep.id.clone();
            let verb = action.label(loc);
            let title = match loc {
                UiLocale::ZhHans => format!("同时{verb}「{pid}」"),
                UiLocale::En => format!("Also {} “{pid}”", verb.to_lowercase()),
            };
            let hint = if action == CompanionAction::Enable {
                loc.pick(
                    "启用前会再单独问你。",
                    "You’ll confirm separately before enabling.",
                )
            } else {
                loc.pick(
                    "安装前会再单独问你权限。",
                    "You’ll review its permissions separately before installation.",
                )
            };
            body = body.child(setting_row(
                title,
                format!("{description}\n{hint}"),
                toggle(
                    stable_element_id("dependency", (&pid, action)),
                    plugins.dependency_selected(&pid),
                    t,
                    self.busy.clone(),
                    model_listener(self.model, move |this, &next, _, cx| {
                        if this.plugins().active_consent_id() == Some(id)
                            && this
                                .plugins()
                                .review_summary()
                                .and_then(|r| r.manifest.dependencies.iter().find(|d| d.id == pid))
                                .and_then(|d| CompanionAction::current(this.plugins(), d))
                                == Some(action)
                            && this.plugins().dependency_selected(&pid) != next
                        {
                            this.app.plugins_mut().select_dependency(id, &pid, next);
                            this.notify_ui(cx);
                        }
                    }),
                ),
                t,
            ));
        }
        body
    }

    fn package(&self, review: &ReviewSummary) -> (String, Div, &'static str) {
        let (loc, t, id) = (self.loc, self.t, self.id);
        let m = &review.manifest;
        let upgrade = review.previous.is_some();
        let delete = self.shell.consent_deletes_data();
        let verb = if upgrade {
            loc.pick("更新", "Update")
        } else {
            loc.pick("安装", "Install")
        };
        let action = match (upgrade, delete) {
            (true, true) => loc.pick("删掉旧数据并更新", "Delete old data and update"),
            (false, true) => loc.pick("删掉旧数据并安装", "Delete old data and install"),
            _ => verb,
        };
        let title = match loc {
            UiLocale::ZhHans => format!("{verb}「{}」", m.name),
            UiLocale::En => format!("{verb} “{}”", m.name),
        };
        let source = if let Some(gh) = &review.github {
            format!("{}/{}", gh.owner, gh.repo)
        } else if review.bundled_upgrade {
            loc.pick("Iris 内置插件", "Iris bundle").into()
        } else {
            loc.pick("本地安装包", "a local package").into()
        };
        let info = match loc {
            UiLocale::ZhHans => format!("{} 版，来自 {source}", m.version),
            UiLocale::En => format!("Version {} from {source}", m.version),
        };
        let mut body = vstack(12.)
            .w_full()
            .min_w_0()
            .child(subtle(info, t))
            .children(self.identity(review));
        let permissions = Permissions::for_package(
            loc,
            m,
            review.previous.as_ref(),
            self.shell.plugins().review_previous_manifest(),
        );
        let changed = !permissions.attention.is_empty() || !permissions.other.is_empty();
        if m.permissions.is_empty() {
            body = body.child(line(
                loc.pick("它不需要任何权限。", "This plugin requests no permissions."),
                t,
            ));
        }
        if upgrade && changed {
            body = body.child(section_label(
                loc.pick("新增或变更的权限", "New or changed permissions"),
                t,
            ));
        }
        if !permissions.attention.is_empty() {
            if !upgrade {
                body = body.child(section_label(loc.pick("需要留意", "Please review"), t));
            }
            body = body.child(permission_list(&permissions.attention, t));
            if m.permissions
                .contains(&iris_api::v2::Capability::ReadLocalFiles)
                && m.permissions.iter().any(|p| {
                    matches!(
                        p,
                        iris_api::v2::Capability::NetHttp
                            | iris_api::v2::Capability::NetWs
                            | iris_api::v2::Capability::NetTcp
                    )
                })
            {
                body = body.child(subtle(
                    loc.pick(
                        "读取的文件内容也可能发到获准连接的地址。",
                        "File contents could also be sent to approved destinations.",
                    ),
                    t,
                ));
            }
        }
        if !permissions.other.is_empty() {
            if !upgrade {
                body = body.child(section_label(loc.pick("它还会", "It can also"), t));
            }
            body = body.child(permission_list(&permissions.other, t));
        }
        if !permissions.removed.is_empty() {
            body = body
                .child(section_label(
                    loc.pick("不再申请", "No longer requested"),
                    t,
                ))
                .child(permission_list(&permissions.removed, t));
        }
        if !permissions.existing.is_empty() {
            let count = permissions.existing.len();
            let label = match loc {
                UiLocale::ZhHans => format!("原有权限和范围 · {count} 项"),
                UiLocale::En => format!("Existing permissions and scope ({count})"),
            };
            body = body.child(self.disclosure(
                "review-existing",
                label,
                |s| &mut s.permissions,
                self.shell.plugin_ui.disclosures.permissions == Some(id),
                || permission_list(&permissions.existing, t),
            ));
        }
        body = self.companions(review, body);
        body = body.child(self.disclosure(
            "review-checksum",
            loc.pick("安装包校验码", "Package checksum").into(),
            |s| &mut s.checksum,
            self.shell.plugin_ui.disclosures.checksum == Some(id),
            || {
                let mono = ThemeFonts::builtin().mono;
                let mut details = vstack(6.)
                    .w_full()
                    .min_w_0()
                    .child(meta_field(
                        loc.pick("插件编号", "Plugin ID"),
                        m.id.clone(),
                        true,
                        t,
                        &mono,
                    ))
                    .child(meta_field(
                        "SHA-256",
                        format_digest_chunks(&review.digest),
                        true,
                        t,
                        &mono,
                    ));
                if let Some(gh) = &review.github {
                    let policy = if gh.is_pinned() {
                        loc.pick("版本已锁定", "Version pinned")
                    } else {
                        loc.pick("支持同源更新", "Eligible for same-repository updates")
                    };
                    let mut source = gh.spec_label();
                    if let Some(tag) = &gh.release_tag {
                        source.push_str(&format!(" · {tag}"));
                    }
                    details = details.child(subtle(format!("{source} · {policy}"), t));
                }
                if m.preset.is_some() {
                    let heading = crate::ui::strings::presets::consent_presets_heading(loc);
                    let location = loc.pick(
                        "安装后在插件详情里查看",
                        "View in plugin details after installation",
                    );
                    details = details.child(subtle(format!("{heading} · {location}"), t));
                }
                details
            },
        ));
        (title, body, action)
    }
}

fn permission_list(rows: &[Row], t: ThemeTokens) -> Div {
    vstack(8.)
        .w_full()
        .min_w_0()
        .children(rows.iter().map(|row| {
            vstack(3.)
                .w_full()
                .min_w_0()
                .child(line(format!("▪   {}", row.label), t))
                .children(
                    row.details
                        .iter()
                        .map(|detail| subtle(detail.clone(), t).pl(px(16.))),
                )
        }))
}

pub(in crate::ui) fn render_host_consent(
    model: &Entity<WindowShell>,
    window: &Window,
    cx: &App,
) -> Option<AnyElement> {
    let m = model.read(cx);
    let input = m.consent_input()?;
    let loc = m.ui_locale();
    // Security prompts never inherit a plugin's theme or fonts.
    let t = ThemeTokens::resolve_scaled("graphite", None, m.settings().ui_size);
    let mut cancel = loc.pick("取消", "Cancel");
    let mut status = None;
    let danger = m.consent_deletes_data();
    let (title, body, submit) = if let Some(id) = m.plugins().active_consent_id() {
        if m.plugins().is_consent_busy(id) {
            status = Some(if m.plugins().origin_summary().is_some() {
                loc.pick("正在授权…", "Authorizing…")
            } else if m
                .plugins()
                .review_summary()
                .is_some_and(|r| r.previous.is_some())
            {
                loc.pick("正在更新…", "Updating…")
            } else {
                loc.pick("正在安装…", "Installing…")
            });
        }
        let ctx = ConsentBodyCtx {
            model,
            shell: m,
            id,
            loc,
            t,
            busy: status.map(Into::into),
        };
        if let Some(origin) = m.plugins().origin_summary() {
            ctx.origin(origin)
        } else {
            let review = m.plugins().review_summary()?;
            ctx.package(review)
        }
    } else {
        let prompt = m.plugin_ui.transfer.as_ref()?;
        let copy = prompt.copy(loc);
        cancel = copy.cancel;
        (
            copy.title,
            vstack(8.)
                .w_full()
                .min_w_0()
                .child(line(copy.detail, t))
                .child(subtle(copy.identity, t)),
            copy.submit,
        )
    };
    type Action = fn(&mut WindowShell, &mut Window, &mut Context<WindowShell>);
    let action = |run: Action| -> ModalCallback<WindowShell> {
        let expected = input.clone();
        Rc::new(move |this, window, cx| {
            if this.consent_input().as_ref() == Some(&expected) && this.is_player_window(window) {
                run(this, window, cx);
            }
        })
    };
    let viewport = window.viewport_size();
    let scrim_top = m.modal_scrim_top(ThemeTokens::of(cx));
    let mut dialog = ModalShellSpec::dialog(
        "host-plugin-consent",
        title,
        scrim_top,
        (f32::from(viewport.width) - 24.).clamp(0., 660.),
        (f32::from(viewport.height) - f32::from(scrim_top) - 24.).clamp(0., 680.),
        cancel,
        submit,
        body.into_any_element(),
        action(WindowShell::cancel_host_consent),
        action(WindowShell::approve_host_consent),
    )
    .with_session_key(input.session())
    .with_submit_busy(status.is_some())
    .with_submit_danger(danger)
    .with_status(status.map(|s| (s.into(), None)));
    if let Some(footer) = &mut dialog.footer {
        footer.submit_key = Some(stable_ui_hash(&input));
    }
    Some(trusted_modal_shell(model, dialog, t, cx))
}

impl ConsentInput {
    fn session(&self) -> (std::mem::Discriminant<Self>, u64) {
        (
            std::mem::discriminant(self),
            match self {
                Self::Origin { id, .. } | Self::Package { id, .. } => id.0,
                Self::Transfer(session) => *session,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn submit_ownership_changes_without_resetting_scroll_and_cannot_cross_prompt_kinds() {
        let package = |inherit, selected| ConsentInput::Package {
            id: Id(7),
            inherit,
            companions: vec![(Some(CompanionAction::Install), selected)],
            busy: false,
        };
        let prior = package(true, true);
        for changed in [package(true, false), package(false, true)] {
            assert_ne!(changed, prior);
            assert_eq!(changed.session(), prior.session());
        }
        let origin = |insecure| ConsentInput::Origin {
            id: Id(7),
            insecure,
            busy: false,
        };
        assert_ne!(origin(false), origin(true));
        assert_ne!(origin(false).session(), prior.session());
        assert_ne!(ConsentInput::Transfer(7).session(), prior.session());
        assert_ne!(ConsentInput::Transfer(7), ConsentInput::Transfer(8));
    }

    #[test]
    fn checksum_expands_to_all_32_bytes() {
        let digest: [u8; 32] = std::array::from_fn(|i| i as u8);
        let chunked = format_digest_chunks(&digest);
        let groups = chunked.split(' ').collect::<Vec<_>>();
        assert_eq!(groups.len(), 8);
        assert!(groups.iter().all(|g| g.len() == 8));
        assert_eq!(
            chunked.replace(' ', ""),
            iris_core::text::hex_encode(&digest)
        );
    }
}
