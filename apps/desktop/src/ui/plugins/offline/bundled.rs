//! Inspect the immutable distribution on a worker. An eligible row can only
//! request a new review. The installer's separate confirmation publishes it.
use super::{
    Action, Desktop, Finished, Page, Target,
    package::{grouped, permission_list, utc},
};
use crate::ui::{
    kit::{ButtonSize, ButtonStyle, ButtonVariant, ThemeTokens, ellipsis_text, hstack, vstack},
    plugins::{
        PluginCenter, Readout,
        presentation::{cmd_btn, digest, fact, reading},
    },
};
use gpui::{Context, Div, FontWeight, Role, Window, div, prelude::*, px, rgba};
use iris_base::{rt::CancelToken, text::hex_encode};
use iris_plugin_host::{
    ProfileMode,
    catalog::{
        CatalogError,
        bundled::{Bundled, Package},
    },
    install::InstallError,
};
use std::{rc::Rc, sync::Arc, time::SystemTime};

fn inspect(cancel: &CancelToken) -> Result<Bundled, CatalogError> {
    if cancel.is_cancelled() {
        return Err(InstallError::Stale.into());
    }
    Bundled::embedded(ProfileMode::Normal)
}

fn failure(error: CatalogError) -> &'static str {
    match error {
        CatalogError::InvalidChecksums => "随附包或内容的摘要不匹配。",
        CatalogError::InvalidDirectory | CatalogError::Mismatch => "随附索引无效或与插件包不一致。",
        CatalogError::IncompatibleApi | CatalogError::MinimumHost => {
            "此版本的播放器不支持随附包要求的接口。"
        }
        _ => "无法核验随附包的完整性。",
    }
}

fn approval_text(release: Result<SystemTime, InstallError>) -> String {
    match release {
        Ok(until) => format!("官方签名审批仅适用于此版本和摘要，有效至 {}", utc(until)),
        Err(InstallError::Revoked) => "此版本或来源已撤销，拒绝安装".to_owned(),
        Err(InstallError::Expired) => "发行审批尚未生效或已过期，拒绝安装".to_owned(),
        Err(InstallError::Untrusted) => "缺少匹配的官方签名审批，拒绝安装".to_owned(),
        Err(_) => "无法核验发行审批，拒绝安装".to_owned(),
    }
}

fn legacy_wasm_source_provider(manifest: &iris_plugin_host::manifest::Manifest) -> bool {
    manifest.source_provider.is_some() && !iris_plugin_host::webdav::declares_provider(manifest)
}

const LEGACY_SOURCE_NOTICE: &str =
    "此冻结 Wasm 包不在“浏览来源”中启用，需使用脚本来源包（如 WebDAV 0.0.14 候选包）。";

pub(in crate::ui::plugins) enum Row {
    Package {
        package: Arc<Package>,
        state: String,
        release: Result<SystemTime, InstallError>,
        installed: bool,
    },
    Error(String),
}

impl Row {
    fn id(&self) -> Option<&str> {
        match self {
            Self::Package { package, .. } => Some(&package.manifest().id),
            Self::Error(_) => None,
        }
    }

    pub(super) fn candidate(&self) -> Option<Arc<Package>> {
        match self {
            Self::Package {
                package,
                release: Ok(_),
                installed: false,
                ..
            } => Some(package.clone()),
            _ => None,
        }
    }

    fn label(&self) -> String {
        match self {
            Self::Error(reason) => reason.clone(),
            Self::Package {
                package,
                state,
                release,
                ..
            } => {
                let manifest = package.manifest();
                let source_note = if legacy_wasm_source_provider(manifest) {
                    format!("\n来源兼容 · {LEGACY_SOURCE_NOTICE}")
                } else {
                    String::new()
                };
                format!(
                    "{} · 版本 {} · API {}\n播放器随附 · 包和内容摘要均与索引一致\n\
                     发行核验 · {}\n仅查本机记录，未联网查询最新撤销状态。\n本资料 · {state}\n\
                     声明权限 · {}{source_note}\n包 SHA-256 · {}\n内容 SHA-256 · {}",
                    manifest.id,
                    manifest.version,
                    manifest.api_version.as_deref().unwrap_or("未声明"),
                    approval_text(*release),
                    permission_list(&manifest.permissions),
                    grouped(&hex_encode(&package.sha256())),
                    grouped(&hex_encode(&package.content_sha256())),
                )
            }
        }
    }

    fn render(&self, t: ThemeTokens) -> Div {
        let Self::Package {
            package,
            state,
            release,
            ..
        } = self
        else {
            return div().w_full().text_color(t.danger).child(self.label());
        };
        let manifest = package.manifest();
        let api = manifest.api_version.as_deref().unwrap_or("未声明");
        let head = hstack(8.)
            .w_full()
            .pb(px(2.))
            .child(
                ellipsis_text(manifest.id.clone())
                    .font_weight(FontWeight::MEDIUM)
                    .text_size(t.text_md),
            )
            .child(
                div()
                    .flex_none()
                    .font_family(t.font_mono)
                    .text_size(t.text_xs)
                    .text_color(t.text_faint)
                    .child(format!("v{} · API {api}", manifest.version)),
            );
        let status = div()
            .when(release.is_err(), |v| v.text_color(t.danger))
            .child(approval_text(*release));
        let sha = |bytes: [u8; 32]| digest(&grouped(&hex_encode(&bytes)), t);
        vstack(4.)
            .w_full()
            .child(head)
            .child(fact("发行核验", status, t))
            .child(fact("本资料", div().child(state.clone()), t))
            .child(fact(
                "声明权限",
                div().child(permission_list(&manifest.permissions)),
                t,
            ))
            .when(legacy_wasm_source_provider(manifest), |v| {
                v.child(fact(
                    "来源兼容",
                    div().text_color(t.text_muted).child(LEGACY_SOURCE_NOTICE),
                    t,
                ))
            })
            .child(fact("包 SHA-256", sha(package.sha256()), t))
            .child(fact("内容 SHA-256", sha(package.content_sha256()), t))
            .child(
                div()
                    .w_full()
                    .pt(px(2.))
                    .text_size(t.text_xs)
                    .text_color(t.text_faint)
                    .child(div().child("播放器随附 · 包和内容摘要均与索引一致"))
                    .child(div().child("仅查本机记录，未联网查询最新撤销状态。")),
            )
    }
}

fn describe(center: &PluginCenter, result: Result<Bundled, CatalogError>) -> Vec<Row> {
    match result {
        Ok(inv) => inv
            .into_packages()
            .map(|package| {
                let (state, release, installed) = center.bundled_status(&package);
                Row::Package {
                    installed,
                    package: Arc::new(package),
                    state,
                    release,
                }
            })
            .collect(),
        Err(err) => vec![Row::Error(format!(
            "{} 已停止核验本组随附包。请使用完整的播放器安装包。",
            failure(err)
        ))],
    }
}

impl Desktop {
    pub(super) fn inspect_bundled(
        &mut self,
        target: Target,
        selected: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        let cancel = self.offline_loading(target, "正在离线核验随附包…", window, cx)?;
        cx.spawn_in(window, async move |view, cx| {
            let guard = cancel.clone();
            let result = cx
                .background_executor()
                .spawn(async move { inspect(&guard) })
                .await;
            if !cancel.is_cancelled() {
                let _ = view.update_in(cx, |view, window, cx| {
                    view.finish_offline(
                        target,
                        &cancel,
                        Ok(Finished::Bundled(result, selected)),
                        window,
                        cx,
                    );
                });
            }
        })
        .detach();
        Ok(())
    }

    pub(super) fn show_bundled(
        &mut self,
        result: Result<Bundled, CatalogError>,
        selected: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let details = describe(self.plugin_center.read(cx), result);
        let focus = if let Some(id) = selected
            && !matches!(details.first(), Some(Row::Error(_)))
        {
            let Some(index) = details.iter().position(|row| row.id() == Some(id)) else {
                return self.offline_list(Err(super::STALE), window, cx);
            };
            index
        } else {
            0
        };
        let Some(panel) = self.plugins.as_mut() else {
            return;
        };
        let mut actions = vec![Action::Refresh, Action::Close];
        for (index, row) in details.iter().enumerate() {
            actions.push(Action::BundleDetails(index));
            if row.candidate().is_some() {
                actions.push(Action::ReviewBundled(index));
            }
        }
        panel.page = Page::with_handles(
            panel.page.snapshot.clone(),
            None,
            None,
            Some(Readout::Bundled(details)),
            actions,
            cx,
        );
        panel.page.focus(Action::BundleDetails(focus), window, cx);
        cx.notify();
    }
}

pub(in crate::ui::plugins) fn report(
    page: &Rc<Page>,
    details: &[Row],
    t: ThemeTokens,
    cx: &Context<Desktop>,
) -> impl IntoElement + use<> {
    reading(
        "plugins-bundle-list",
        "本次离线核验结果。Tab 切换随附包，上下键滚动。核验不会安装、授权或运行插件。",
        &page.list,
        t,
    )
    .accessibility_id("plugins-bundle-list")
    .gap(px(0.))
    .py(px(8.))
    .children(details.iter().enumerate().map(|(index, row)| {
        let review = Action::ReviewBundled(index);
        vstack(4.)
            .w_full()
            .flex_none()
            .py(px(4.))
            .when(index > 0, |v| v.border_t_1().border_color(t.line))
            .child(
                div()
                    .id(("plugins-bundle-details", index))
                    .accessibility_id(format!("plugins-bundle-details-{index}"))
                    .track_focus(page.handle(Action::BundleDetails(index)))
                    .role(Role::Group)
                    .aria_label(row.label())
                    .mx(px(-9.))
                    .px(px(8.))
                    .py(px(6.))
                    .rounded(t.r_sm)
                    .border_1()
                    .border_color(rgba(0))
                    .focus_visible(move |s| s.border_color(t.line_strong))
                    .child(row.render(t)),
            )
            .when_some(row.id().filter(|_| page.has(review)), |v, id| {
                v.child(hstack(6.).justify_end().child(cmd_btn(
                    page,
                    review,
                    format!("plugins-bundle-review-{index}"),
                    (format!("核对随附包 {id} 的来源和安装权限"), "核对安装"),
                    ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Sm),
                    t,
                    cx,
                )))
            })
    }))
}

#[cfg(test)]
mod tests;
