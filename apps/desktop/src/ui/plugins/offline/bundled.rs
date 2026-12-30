//! Read-only inspection on the regular package-review worker. The result
//! contains display text only. There is no install, grant or run action.
use super::{
    Action, Desktop, Finished, Page, Target,
    package::{grouped, utc},
};
use crate::ui::{
    kit::{
        BadgeTone, Glyph, IconSize, ThemeTokens, badge, ellipsis_text, hbetween, hstack, icons,
        vstack,
    },
    plugins::{PluginCenter, Readout, presentation::permission_name},
};
use gpui::{Context, Div, FontWeight, Role, Window, div, prelude::*, px};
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

fn bundled_card_content(text: &str, t: ThemeTokens) -> (bool, Div) {
    let mut lines = text.lines();
    let Some(first) = lines.next() else {
        return (false, div());
    };
    let head_parts: Vec<&str> = first.split(" · ").collect();
    let (Some(plugin_id), Some(ver_part), Some(api_part)) = (
        head_parts.first().copied(),
        head_parts.get(1).and_then(|s| s.strip_prefix("版本 ")),
        head_parts.get(2).and_then(|s| s.strip_prefix("API ")),
    ) else {
        let error_body = vstack(6.)
            .w_full()
            .child(
                hstack(6.)
                    .child(div().flex_none().size(px(6.)).bg(t.danger))
                    .child(badge("核验未通过", BadgeTone::Danger, t)),
            )
            .child(
                div()
                    .w_full()
                    .text_size(t.text_sm)
                    .text_color(t.danger)
                    .child(text.to_owned()),
            );
        return (true, error_body);
    };

    let mut integrity_line: Option<&str> = None;
    let mut approval_line: Option<&str> = None;
    let mut offline_note: Option<&str> = None;
    let mut profile_state: Option<&str> = None;
    let mut permissions_raw: Option<&str> = None;
    let mut pkg_sha: Option<&str> = None;
    let mut content_sha: Option<&str> = None;
    let mut extra_lines: Vec<&str> = Vec::new();

    for line in lines {
        if let Some(rest) = line.strip_prefix("发行核验 · ") {
            approval_line = Some(rest);
        } else if let Some(rest) = line.strip_prefix("本资料 · ") {
            profile_state = Some(rest);
        } else if let Some(rest) = line.strip_prefix("声明权限 · ") {
            permissions_raw = Some(rest);
        } else if let Some(rest) = line.strip_prefix("包 SHA-256 · ") {
            pkg_sha = Some(rest);
        } else if let Some(rest) = line.strip_prefix("内容 SHA-256 · ") {
            content_sha = Some(rest);
        } else if line.starts_with("播放器随附") {
            integrity_line = Some(line);
        } else if line.contains("未联网查询最新撤销状态") {
            offline_note = Some(line);
        } else if !line.trim().is_empty() {
            extra_lines.push(line);
        }
    }

    let (trust_label, trust_tone, is_danger) = match approval_line {
        Some(line) if line.contains("有效至") => ("官方审批有效", BadgeTone::Accent, false),
        Some(line) if line.contains("已撤销") => ("已撤销", BadgeTone::Danger, true),
        Some(line) if line.contains("已过期") || line.contains("尚未生效") => {
            ("审批已失效", BadgeTone::Danger, true)
        }
        Some(_) => ("待签名审批", BadgeTone::Danger, true),
        None => ("未核验", BadgeTone::Muted, false),
    };

    let tile_color = if is_danger { t.danger } else { t.accent };
    let header = hbetween(8.)
        .w_full()
        .flex_wrap()
        .gap_y(px(4.))
        .child(
            hstack(8.)
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .size(px(26.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(t.r_sm)
                        .bg(t.surface)
                        .border_1()
                        .border_color(if is_danger { t.danger } else { t.line })
                        .child(icons::render(Glyph::Puzzle, IconSize::Sm, tile_color, t)),
                )
                .child(
                    ellipsis_text(plugin_id.to_owned())
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(t.text_md)
                        .text_color(t.text),
                )
                .child(badge(format!("v{ver_part}"), BadgeTone::Neutral, t))
                .child(badge(format!("API {api_part}"), BadgeTone::Muted, t)),
        )
        .child(
            hstack(4.)
                .flex_none()
                .child(badge("随附", BadgeTone::Neutral, t))
                .child(badge(trust_label, trust_tone, t)),
        );

    let mut body = vstack(8.).w_full().child(header);

    let mut meta = vstack(4.)
        .w_full()
        .p(px(8.))
        .rounded(t.r_sm)
        .bg(t.surface)
        .border_1()
        .border_color(t.line);
    if let Some(line) = integrity_line {
        meta = meta.child(
            hstack(6.)
                .w_full()
                .child(icons::render(Glyph::Check, IconSize::Sm, t.accent, t))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(t.text_xs)
                        .text_color(t.text_muted)
                        .child(line.to_owned()),
                ),
        );
    }
    if let Some(line) = approval_line {
        meta = meta.child(
            hstack(6.)
                .w_full()
                .items_start()
                .child(
                    div()
                        .flex_none()
                        .text_size(t.text_xs)
                        .text_color(t.text_dim)
                        .child("发行核验"),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(t.text_xs)
                        .text_color(if is_danger { t.danger } else { t.text })
                        .child(line.to_owned()),
                ),
        );
    }
    if let Some(state) = profile_state {
        meta = meta.child(
            hstack(6.)
                .w_full()
                .items_start()
                .child(
                    div()
                        .flex_none()
                        .text_size(t.text_xs)
                        .text_color(t.text_dim)
                        .child("本资料"),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(t.text_xs)
                        .text_color(t.text_muted)
                        .child(state.to_owned()),
                ),
        );
    }
    if let Some(note) = offline_note {
        meta = meta.child(
            div()
                .w_full()
                .text_size(t.text_xs)
                .text_color(t.text_faint)
                .child(note.to_owned()),
        );
    }
    body = body.child(meta);

    if let Some(perms) = permissions_raw {
        let mut pills = div().w_full().flex().flex_wrap().items_center().gap(px(4.));
        pills = pills.child(
            div()
                .flex_none()
                .text_size(t.text_xs)
                .text_color(t.text_dim)
                .mr(px(4.))
                .child("声明权限"),
        );
        if perms == "无" || perms.is_empty() {
            pills = pills.child(badge("无", BadgeTone::Muted, t));
        } else {
            for perm in perms.split('、') {
                pills = pills.child(badge(perm.to_owned(), BadgeTone::Neutral, t));
            }
        }
        body = body.child(pills);
    }

    if pkg_sha.is_some() || content_sha.is_some() {
        let mut digests = vstack(3.)
            .w_full()
            .pt(px(6.))
            .border_t_1()
            .border_color(t.line);
        for (label, digest) in [("包 SHA-256", pkg_sha), ("内容 SHA-256", content_sha)] {
            if let Some(hex) = digest {
                digests = digests.child(
                    hstack(6.)
                        .w_full()
                        .items_start()
                        .child(
                            div()
                                .flex_none()
                                .text_size(t.text_xs)
                                .text_color(t.text_faint)
                                .child(label),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_family(t.font_mono)
                                .text_size(t.text_xs)
                                .text_color(t.text_dim)
                                .child(hex.to_owned()),
                        ),
                );
            }
        }
        body = body.child(digests);
    }

    for extra in extra_lines {
        body = body.child(
            div()
                .w_full()
                .text_size(t.text_xs)
                .text_color(t.text_dim)
                .child(extra.to_owned()),
        );
    }

    (is_danger, body)
}

pub(in crate::ui::plugins) fn report(
    page: &Page,
    details: &[String],
    height: f32,
    t: ThemeTokens,
) -> impl IntoElement + use<> {
    let mut list = div()
        .id("plugins-bundle-list")
        .accessibility_id("plugins-bundle-list")
        .role(Role::Group)
        .aria_label("本次离线核验结果。Tab 切换随附包，上下键滚动。核验不会安装、授权或运行插件。")
        .flex()
        .flex_col()
        .gap(t.sp_2)
        .max_h(px(height))
        .overflow_y_scroll()
        .track_scroll(&page.list);
    for (index, text) in details.iter().enumerate() {
        let (is_danger, content) = bundled_card_content(text, t);
        list = list.child(
            div()
                .id(("plugins-bundle-details", index))
                .accessibility_id(format!("plugins-bundle-details-{index}"))
                .track_focus(page.handle(Action::BundleDetails(index)))
                .role(Role::Group)
                .aria_label(text.clone())
                .flex_none()
                .p(px(10.))
                .rounded(t.r_md)
                .bg(if is_danger { t.danger_tint } else { t.bg })
                .border_1()
                .border_color(if is_danger { t.danger } else { t.line })
                .focus_visible(move |style| style.border_color(t.accent))
                .child(content),
        );
    }
    list
}

#[cfg(test)]
mod tests;
