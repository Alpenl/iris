//! Read-only inspection on the regular package-review worker. The result
//! contains display text only. There is no install, grant or run action.
use super::{
    Action, Desktop, Finished, Page, Target,
    package::{grouped, utc},
};
use crate::ui::plugins::{ACCENT, LINE, PluginCenter, Readout, presentation::permission_name};
use gpui::{Context, Role, Window, div, prelude::*, px, rgb};
use iris_base::{rt::CancelToken, text::hex_encode};
use iris_plugin_host::{
    ProfileMode,
    catalog::{
        CatalogError,
        bundled::{Bundled, Package},
    },
    install::InstallError,
};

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

fn package_details(center: &PluginCenter, package: &Package) -> String {
    let manifest = package.manifest();
    let (state, release) = center.bundled_status(package);
    let approval = match release {
        Ok(until) => format!("官方签名审批仅适用于此版本和摘要，有效至 {}", utc(until)),
        Err(InstallError::Revoked) => "此版本或来源已撤销，拒绝安装".to_owned(),
        Err(InstallError::Expired) => "发行审批尚未生效或已过期，拒绝安装".to_owned(),
        Err(InstallError::Untrusted) => "缺少匹配的官方签名审批，拒绝安装".to_owned(),
        Err(_) => "无法核验发行审批，拒绝安装".to_owned(),
    };
    let permissions = manifest
        .permissions
        .iter()
        .map(|&cap| permission_name(cap))
        .collect::<Vec<_>>()
        .join("、");
    let permissions = if permissions.is_empty() {
        "无"
    } else {
        &permissions
    };
    format!(
        "{} · 版本 {} · API {}\n播放器随附 · 包和内容摘要均与索引一致\n\
         发行核验 · {approval}\n仅查本机记录，未联网查询最新撤销状态。\n本资料 · {state}\n\
         声明权限 · {permissions}\n包 SHA-256 · {}\n内容 SHA-256 · {}",
        manifest.id,
        manifest.version,
        manifest.api_version.as_deref().unwrap_or("未声明"),
        grouped(&hex_encode(&package.sha256())),
        grouped(&hex_encode(&package.content_sha256())),
    )
}

fn describe(center: &PluginCenter, result: Result<Bundled, CatalogError>) -> Vec<String> {
    let inventory = match result {
        Ok(inventory) => inventory,
        Err(error) => {
            return vec![format!(
                "{} 已停止核验本组随附包。请使用完整的播放器安装包。",
                failure(error)
            )];
        }
    };
    inventory
        .packages()
        .iter()
        .map(|package| package_details(center, package))
        .collect()
}

impl Desktop {
    pub(super) fn inspect_bundled(
        &mut self,
        target: Target,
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
                    view.finish_offline(target, &cancel, Ok(Finished::Bundled(result)), window, cx);
                });
            }
        })
        .detach();
        Ok(())
    }

    pub(super) fn show_bundled(
        &mut self,
        result: Result<Bundled, CatalogError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = self.plugins.as_mut() else {
            return;
        };
        let details = describe(self.plugin_center.read(cx), result);
        let mut actions = vec![Action::Refresh, Action::Close];
        actions.extend((0..details.len()).map(Action::BundleDetails));
        panel.page = Page::run_page(
            panel.page.snapshot.clone(),
            None,
            Some(Readout::Bundled(details)),
            actions,
            cx,
        );
        panel.page.focus(Action::BundleDetails(0), window, cx);
        cx.notify();
    }
}

pub(in crate::ui::plugins) fn report(
    page: &Page,
    details: &[String],
    height: f32,
) -> impl IntoElement + use<> {
    let mut list = div()
        .id("plugins-bundle-list")
        .accessibility_id("plugins-bundle-list")
        .role(Role::Group)
        .aria_label("本次离线核验结果。Tab 切换随附包，上下键滚动。核验不会安装、授权或运行插件。")
        .flex()
        .flex_col()
        .gap(px(8.))
        .max_h(px(height))
        .overflow_y_scroll()
        .track_scroll(&page.list);
    for (index, text) in details.iter().enumerate() {
        list = list.child(
            div()
                .id(("plugins-bundle-details", index))
                .accessibility_id(format!("plugins-bundle-details-{index}"))
                .track_focus(page.handle(Action::BundleDetails(index)))
                .role(Role::Group)
                .aria_label(text.clone())
                .flex_none()
                .p(px(8.))
                .border_1()
                .border_color(rgb(LINE))
                .focus_visible(|style| style.border_color(rgb(ACCENT)))
                .child(text.clone()),
        );
    }
    list
}

#[cfg(test)]
mod tests;
