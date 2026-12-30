//! Every control uses the player's command button and a handle owned by one
//! page. Permission labels are host copy, never text supplied by a plugin.
//! Host-controlled plugin management and consent dialogs always render with
//! host `self.appearance` tokens (never a plugin workspace theme override).
use super::{
    Action, Change, Desktop, Grant, PAGE_SIZE, Page, Panel, Readout, Status,
    catalog::{Item, Tag},
    command_button, consent, offline, profile,
};
use crate::ui::kit::{
    BadgeTone, BannerTone, ButtonSize, ButtonStyle, ButtonVariant, Glyph, IconSize, ThemeTokens,
    active_accent_bar, badge, dock_sep, ellipsis_text, hbetween, hstack, icons, inset_card,
    modal_backdrop, section_header, status_banner, style_button, vstack,
};
use gpui::{
    Context, Div, FontWeight, MouseButton, Role, SharedString, Stateful, Window, div, prelude::*,
    px, relative, rgba,
};
use iris_plugin_host::Capability;
use std::rc::Rc;

pub(super) fn permission_name(capability: Capability) -> &'static str {
    use Capability::*;
    match capability {
        ReadState => "读取播放状态",
        ControlPlayback => "控制播放和窗口",
        MediaSource => "提供媒体来源",
        UrlResolver => "解析媒体链接",
        MediaEnhance => "补充媒体信息",
        Annotations => "管理标注",
        Secrets => "使用凭据存储",
        Notifications => "发送通知",
        UiSidebar => "显示侧栏",
        UiDockPanel => "显示停靠面板",
        UiTextChanges => "接收文本变更",
        InsertVideoFrame => "插入视频帧",
        ReadSubtitleCue => "读取字幕片段",
        TranscribeAudio => "转写音频",
        ReadMediaAudio => "读取媒体音频片段",
        ReadSelectedResource => "按需读取本次选中的资源片段",
        ReadLocalFiles => "读取指定本地文件",
        UiStatus => "显示状态项",
        UiOverlay => "叠加画面",
        UiToolbar => "显示工具栏按钮",
        UiModal => "显示对话框",
        UiTheme => "更改主题",
        NetHttp => "发送 HTTP 请求",
        UploadSelection => "上传所选内容",
        NetWs => "连接 WebSocket",
        NetTcp => "建立 TCP 连接",
        ReadChapters => "读取章节",
        SubtitleTranslate => "发送字幕进行翻译",
    }
}

fn is_sensitive_capability(capability: Capability) -> bool {
    matches!(
        capability,
        Capability::UiTheme
            | Capability::MediaSource
            | Capability::Secrets
            | Capability::ReadMediaAudio
            | Capability::ReadLocalFiles
            | Capability::ReadSelectedResource
            | Capability::ControlPlayback
    )
}

fn capability_risk_badge(capability: Capability, t: ThemeTokens) -> Option<Div> {
    if consent::is_outbound(capability) {
        Some(badge("外发", BadgeTone::Danger, t))
    } else if is_sensitive_capability(capability) {
        Some(badge("敏感", BadgeTone::Accent, t))
    } else {
        None
    }
}

struct DetailMeta<'a> {
    version: Option<&'a str>,
    api: Option<&'a str>,
    pinned: bool,
    suspended: bool,
    revoked: bool,
    sha256: Option<&'a str>,
    other: Vec<&'a str>,
}

impl<'a> DetailMeta<'a> {
    fn parse(detail: Option<&'a str>) -> Self {
        let mut meta = Self {
            version: None,
            api: None,
            pinned: false,
            suspended: false,
            revoked: false,
            sha256: None,
            other: Vec::new(),
        };
        let Some(raw) = detail else {
            return meta;
        };
        for part in raw.split(" · ") {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(ver) = trimmed.strip_prefix("版本 ") {
                meta.version = Some(ver);
            } else if let Some(api) = trimmed.strip_prefix("接口 ") {
                meta.api = Some(api);
            } else if trimmed == "已固定" {
                meta.pinned = true;
            } else if trimmed == "已停用" {
                meta.suspended = true;
            } else if trimmed == "此版本已撤销" {
                meta.revoked = true;
            } else if let Some(hash) = trimmed.strip_prefix("SHA-256 ") {
                meta.sha256 = Some(hash);
            } else {
                meta.other.push(trimmed);
            }
        }
        meta
    }
}

fn item_kind_glyph(tags: &[Tag]) -> Glyph {
    if tags
        .iter()
        .any(|t| matches!(t, Tag::Workspace | Tag::Preset | Tag::Theme))
    {
        Glyph::Layers
    } else if tags.contains(&Tag::Source) {
        Glyph::Globe
    } else if tags.contains(&Tag::Viewer) {
        Glyph::FilePath
    } else {
        Glyph::Puzzle
    }
}

fn status_tone(status: Status) -> BadgeTone {
    match status {
        Status::Enabled | Status::Running | Status::Granted | Status::Compatible => {
            BadgeTone::Accent
        }
        Status::Unverified | Status::Incompatible => BadgeTone::Danger,
        Status::Disabled | Status::All => BadgeTone::Muted,
    }
}

fn kind_tile(item: &Item, large: bool, t: ThemeTokens) -> Div {
    let danger = matches!(item.status, Status::Unverified | Status::Incompatible);
    let active = matches!(
        item.status,
        Status::Enabled | Status::Running | Status::Granted | Status::Compatible
    );
    let icon_sz = if large { IconSize::Md } else { IconSize::Sm };
    let box_px = if large { 32. } else { 24. };
    let fg = if danger {
        t.danger
    } else if active {
        t.accent
    } else {
        t.text_faint
    };
    div()
        .size(px(box_px))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(t.r_sm)
        .bg(t.surface)
        .border_1()
        .border_color(if danger { t.danger } else { t.line })
        .child(icons::render(item_kind_glyph(&item.tags), icon_sz, fg, t))
}

fn action_button(
    page: &Rc<Page>,
    action: Action,
    id: impl Into<SharedString>,
    name: impl Into<SharedString>,
    style: ButtonStyle,
    t: ThemeTokens,
    cx: &Context<Desktop>,
) -> Stateful<Div> {
    let focus = page.handle(action);
    let active = page.clone();
    style_button(
        command_button(id, name, focus, cx, move |view, window, cx| {
            view.plugin_action(&active, action, window, cx);
        }),
        style,
        t,
    )
}

fn status(
    id: &'static str,
    message: impl Into<SharedString>,
    tone: BannerTone,
    t: ThemeTokens,
) -> Stateful<Div> {
    status_banner(id, message, tone, t)
}

fn listing(page: &Rc<Page>, t: ThemeTokens, cx: &Context<Desktop>) -> Div {
    let data = &page.snapshot;
    // Direct children of `#plugins-list` MUST stay 1-to-1 with `data.page()`
    // so `page.list.scroll_to_item(row % PAGE_SIZE)` lands on the exact row.
    let mut list = div()
        .id("plugins-list")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .gap(px(2.))
        .overflow_y_scroll()
        .track_scroll(&page.list);
    for i in data.page() {
        let item = &data.items[i];
        let id = item.owner.id();
        let selected = i == data.selected;
        let label = format!("{}，{}", id, item.status.label());
        let meta = DetailMeta::parse(item.detail.as_deref());
        let focus = page.handle(Action::Select(i));
        let active = page.clone();
        let row = command_button(
            format!("plugins-row-{id}"),
            label,
            focus,
            cx,
            move |view, window, cx| {
                view.plugin_action(&active, Action::Select(i), window, cx);
            },
        )
        .aria_selected(selected)
        .relative()
        .w_full()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(8.))
        .px(px(8.))
        .py(px(6.))
        .rounded(t.r_sm)
        .border_1()
        .border_color(if selected { t.line_strong } else { rgba(0) })
        .bg(if selected { t.selected } else { rgba(0) })
        .cursor_pointer()
        .text_color(if selected { t.text } else { t.text_muted })
        .when(!selected, |el| {
            el.hover(move |s| s.bg(t.hover).text_color(t.text))
        })
        .active(move |s| s.bg(t.selected))
        .focus_visible(move |s| s.border_color(t.accent))
        .when(selected, |el| el.child(active_accent_bar(t)))
        .child(kind_tile(item, false, t))
        .child(
            vstack(2.)
                .flex_1()
                .min_w_0()
                .child(
                    ellipsis_text(id.to_owned())
                        .text_size(t.text_sm)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if selected { t.text } else { t.text_muted }),
                )
                .child(
                    hstack(4.)
                        .flex_wrap()
                        .child(badge(item.status.label(), status_tone(item.status), t))
                        .when_some(meta.version, |r, ver| {
                            r.child(
                                div()
                                    .flex_none()
                                    .font_family(t.font_mono)
                                    .text_size(t.text_xs)
                                    .text_color(t.text_faint)
                                    .child(format!("v{ver}")),
                            )
                        })
                        .when_some(meta.api, |r, api| {
                            r.child(
                                div()
                                    .flex_none()
                                    .font_family(t.font_mono)
                                    .text_size(t.text_xs)
                                    .text_color(t.text_faint)
                                    .child(format!("API {api}")),
                            )
                        })
                        .when(meta.pinned, |r| {
                            r.child(badge("已固定", BadgeTone::Neutral, t))
                        }),
                ),
        );
        list = list.child(row);
    }
    let page_range = data.page();
    div()
        .w(relative(0.38))
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .p(px(4.))
                .rounded(t.r_md)
                .bg(t.bg)
                .border_1()
                .border_color(t.line)
                .child(list),
        )
        .when(data.items.len() > PAGE_SIZE, |column| {
            column.child(
                hbetween(6.)
                    .w_full()
                    .child(
                        action_button(
                            page,
                            Action::Previous,
                            "plugins-previous",
                            "上一组插件",
                            ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Xs),
                            t,
                            cx,
                        )
                        .child(icons::render(Glyph::Prev, IconSize::Sm, t.text_dim, t))
                        .child("上一组"),
                    )
                    .child(
                        div()
                            .flex_none()
                            .font_family(t.font_mono)
                            .text_size(t.text_xs)
                            .text_color(t.text_faint)
                            .child(format!(
                                "{}-{} / {}",
                                page_range.start + 1,
                                page_range.end,
                                data.items.len()
                            )),
                    )
                    .child(
                        action_button(
                            page,
                            Action::Next,
                            "plugins-next",
                            "下一组插件",
                            ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Xs),
                            t,
                            cx,
                        )
                        .child("下一组")
                        .child(icons::render(
                            Glyph::Next,
                            IconSize::Sm,
                            t.text_dim,
                            t,
                        )),
                    ),
            )
        })
}

fn details(page: &Rc<Page>, t: ThemeTokens, cx: &Context<Desktop>) -> Div {
    let Some(item) = page.snapshot.current() else {
        return div();
    };
    let meta = DetailMeta::parse(item.detail.as_deref());
    let is_danger =
        matches!(item.status, Status::Unverified | Status::Incompatible) || meta.revoked;
    let is_active = matches!(
        item.status,
        Status::Enabled | Status::Running | Status::Granted
    );
    let dot_color = if is_danger {
        t.danger
    } else if is_active {
        t.accent
    } else {
        t.text_faint
    };

    let mut header_card = inset_card(8., t)
        .border_color(if is_danger { t.danger } else { t.line })
        .child(
            hbetween(8.)
                .w_full()
                .flex_wrap()
                .gap_y(px(6.))
                .child(
                    hstack(8.)
                        .flex_1()
                        .min_w_0()
                        .child(kind_tile(item, true, t))
                        .child(
                            vstack(3.)
                                .flex_1()
                                .min_w_0()
                                .child(
                                    hstack(6.)
                                        .w_full()
                                        .child(
                                            ellipsis_text(item.owner.id().to_owned())
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_size(t.text_md)
                                                .text_color(t.text),
                                        )
                                        .when_some(meta.version, |r, ver| {
                                            r.child(badge(format!("v{ver}"), BadgeTone::Neutral, t))
                                        })
                                        .when_some(meta.api, |r, api| {
                                            r.child(badge(
                                                format!("API {api}"),
                                                BadgeTone::Muted,
                                                t,
                                            ))
                                        }),
                                )
                                .child(
                                    hstack(6.)
                                        .flex_wrap()
                                        .child(div().flex_none().size(px(6.)).bg(dot_color))
                                        .child(badge(
                                            item.status.label(),
                                            status_tone(item.status),
                                            t,
                                        ))
                                        .when(meta.pinned, |r| {
                                            r.child(badge("已固定", BadgeTone::Neutral, t))
                                        })
                                        .when(meta.suspended, |r| {
                                            r.child(badge("已停用", BadgeTone::Muted, t))
                                        })
                                        .when(meta.revoked, |r| {
                                            r.child(badge("此版本已撤销", BadgeTone::Danger, t))
                                        }),
                                ),
                        ),
                )
                .child(
                    hstack(6.)
                        .flex_none()
                        .when(item.configurable, |row| {
                            row.child(
                                action_button(
                                    page,
                                    Action::Preview,
                                    "plugins-preview",
                                    format!("预览并启用本窗工作区 {}", item.owner.id()),
                                    ButtonStyle::new(ButtonVariant::Primary, ButtonSize::Sm),
                                    t,
                                    cx,
                                )
                                .child("启用…"),
                            )
                        })
                        .when(!page.snapshot.offers.is_empty(), |row| {
                            row.child(
                                action_button(
                                    page,
                                    Action::ReviewRun,
                                    "plugins-review-run",
                                    format!("查看 {} 的可用功能和授权", item.owner.id()),
                                    ButtonStyle::new(ButtonVariant::Primary, ButtonSize::Sm),
                                    t,
                                    cx,
                                )
                                .child("功能…"),
                            )
                        })
                        .when(item.can_disable(), |row| {
                            row.child(
                                action_button(
                                    page,
                                    Action::Change(Change::Disable),
                                    "plugins-disable",
                                    format!("在此资料的全部窗口停用 {}", item.owner.id()),
                                    ButtonStyle::new(ButtonVariant::Danger, ButtonSize::Sm),
                                    t,
                                    cx,
                                )
                                .child("停用"),
                            )
                        }),
                ),
        );

    if !item.tags.is_empty() || !meta.other.is_empty() {
        let mut chip_row = div().w_full().flex().flex_wrap().items_center().gap(px(4.));
        for tag in &item.tags {
            chip_row = chip_row.child(badge(tag.label(), BadgeTone::Neutral, t));
        }
        for other in &meta.other {
            chip_row = chip_row.child(badge((*other).to_owned(), BadgeTone::Muted, t));
        }
        header_card = header_card.child(chip_row);
    }

    if let Some(hash) = meta.sha256 {
        header_card = header_card.child(
            hstack(6.)
                .w_full()
                .pt(px(4.))
                .border_t_1()
                .border_color(t.line)
                .child(
                    div()
                        .flex_none()
                        .text_size(t.text_xs)
                        .text_color(t.text_faint)
                        .child("SHA-256"),
                )
                .child(
                    ellipsis_text(hash.to_owned())
                        .flex_1()
                        .font_family(t.font_mono)
                        .text_size(t.text_xs)
                        .text_color(t.text_dim),
                ),
        );
    }

    let mut details = div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .flex_1()
        .min_w_0()
        .min_h_0()
        .child(header_card);

    if item.permissions.is_empty() {
        let (label, tone) = if item.status == Status::Unverified {
            ("未核验发布者或安装包，无法启用。", BannerTone::Danger)
        } else if item.owner.registration().is_none() {
            ("目录没有权限提示。", BannerTone::Info)
        } else {
            ("未声明额外权限", BannerTone::Info)
        };
        return details.child(status("plugins-no-permission", label, tone, t));
    }

    let granted_count = item
        .permissions
        .iter()
        .filter(|(_, grant)| grant.granted())
        .count();
    let count_pill = badge(
        if granted_count > 0 {
            format!("已授 {granted_count} / {}", item.permissions.len())
        } else {
            format!("{} 项", item.permissions.len())
        },
        if granted_count > 0 {
            BadgeTone::Accent
        } else {
            BadgeTone::Neutral
        },
        t,
    );
    details = details.child(section_header(
        "权限声明与授权",
        Some(count_pill.into_any_element()),
        t,
    ));

    // Direct children of `#plugins-permissions` MUST stay 1-to-1 with
    // `item.permissions` so `page.permissions.scroll_to_item(position)` aligns.
    let mut rows = div()
        .id("plugins-permissions")
        .track_focus(page.handle(Action::Permissions))
        .role(Role::Group)
        .aria_label("权限声明与授权，按上下方向键逐行查看")
        .rounded(t.r_md)
        .bg(t.bg)
        .border_1()
        .border_color(t.line)
        .focus_visible(move |s| s.border_color(t.accent))
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(&page.permissions);
    for (i, &(cap, grant)) in item.permissions.iter().enumerate() {
        let permission = permission_name(cap);
        let (state, state_tone) = match grant {
            Grant::None => ("未授权", BadgeTone::Muted),
            Grant::User => ("已授权", BadgeTone::Accent),
            Grant::Delegated => ("已委托", BadgeTone::Accent),
            Grant::Hint => ("目录提示", BadgeTone::Neutral),
        };
        let label = format!("{permission}，{state}");
        let row = div()
            .id(("plugins-permission", i))
            .flex()
            .flex_none()
            .min_h(px(34.))
            .px(px(10.))
            .py(px(5.))
            .when(i > 0, |r| r.border_t_1().border_color(t.line))
            .items_center()
            .gap(px(6.))
            .child(
                hstack(6.)
                    .flex_1()
                    .min_w_0()
                    .child(ellipsis_text(permission).text_size(t.text_sm).text_color(
                        if grant.granted() {
                            t.text
                        } else {
                            t.text_muted
                        },
                    ))
                    .when_some(capability_risk_badge(cap, t), |r, pill| r.child(pill)),
            )
            .child(badge(state, state_tone, t));
        rows = rows.child(if !grant.granted() {
            row.role(Role::Group).aria_label(label)
        } else {
            row.child(
                action_button(
                    page,
                    Action::Change(Change::Revoke(cap)),
                    format!("plugins-revoke-{i}"),
                    format!("{}，{label}，撤销此资料的全部相关授权", item.owner.id()),
                    ButtonStyle::new(ButtonVariant::Danger, ButtonSize::Xs),
                    t,
                    cx,
                )
                .child("撤销"),
            )
        });
    }
    details.child(rows)
}

fn consent_kv_row(
    key: &str,
    value: &str,
    mono: bool,
    highlight: Option<gpui::Rgba>,
    t: ThemeTokens,
) -> Div {
    hstack(8.)
        .w_full()
        .items_start()
        .child(
            div()
                .flex_none()
                .text_size(t.text_xs)
                .text_color(t.text_faint)
                .child(key.to_owned()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .when(mono, |d| d.font_family(t.font_mono))
                .text_size(if mono { t.text_xs } else { t.text_sm })
                .text_color(highlight.unwrap_or(t.text))
                .child(value.to_owned()),
        )
}

fn review_panel(
    page: &Rc<Page>,
    review: &super::activation::Review,
    height: f32,
    t: ThemeTokens,
    cx: &Context<Desktop>,
) -> Div {
    let plan = &review.plan;
    let mut effects = vec![format!("只在此窗口启用 {}", plan.owner.id())];
    let detail_raw = page
        .snapshot
        .current()
        .and_then(|item| item.detail.as_deref());
    if let Some(identity) = detail_raw {
        effects.push(identity.to_owned());
    }
    let mut items: Vec<(bool, String)> = Vec::new();
    if review.replacing {
        let text = "会替换当前工作区。".to_owned();
        effects.push(text.clone());
        items.push((true, text));
    }
    if let Some(surface) = &plan.surface {
        let edge = if surface.left { "左" } else { "右" };
        let commands = surface
            .commands
            .iter()
            .map(|cmd| cmd.zh())
            .collect::<Vec<_>>()
            .join("、");
        let text = if commands.is_empty() {
            format!("在{edge}侧放置内容面板。")
        } else {
            format!("在{edge}侧显示{commands}。")
        };
        effects.push(text.clone());
        items.push((false, text));
        if surface.content {
            let note = "内容面板不会自动启动查看器。".to_owned();
            effects.push(note.clone());
            items.push((false, note));
        }
    }
    if let Some(open) = plan.directory {
        let text = if open {
            "展开目录。"
        } else {
            "收起目录。"
        }
        .to_owned();
        effects.push(text.clone());
        items.push((false, text));
    }
    if plan.needs_theme {
        let text = "允许更改本窗配色，授权一小时，关闭窗口时终止。".to_owned();
        effects.push(text.clone());
        items.push((true, text));
    } else if plan.colors.is_some() {
        let text = "使用预设指定的内置主题。".to_owned();
        effects.push(text.clone());
        items.push((false, text));
    }
    if plan.skipped {
        let text = "其余窗口、播放和来源设置保持原样。".to_owned();
        effects.push(text.clone());
        items.push((false, text));
    }
    let safe_note = "不运行插件代码。可用“恢复”退出。".to_owned();
    effects.push(safe_note.clone());
    let label = effects.join("\n");
    let confirm = if plan.needs_theme {
        "同意主题权限并启用"
    } else {
        "确认启用"
    };
    let meta = DetailMeta::parse(detail_raw);

    let identity_card = inset_card(6., t)
        .child(
            hbetween(8.)
                .w_full()
                .flex_wrap()
                .gap_y(px(4.))
                .child(
                    hstack(6.)
                        .flex_1()
                        .min_w_0()
                        .child(icons::render(Glyph::Layers, IconSize::Sm, t.accent, t))
                        .child(
                            ellipsis_text(plan.owner.id().to_owned())
                                .font_weight(FontWeight::MEDIUM)
                                .text_size(t.text_md)
                                .text_color(t.text),
                        )
                        .when_some(meta.version, |r, ver| {
                            r.child(badge(format!("v{ver}"), BadgeTone::Neutral, t))
                        }),
                )
                .child(
                    hstack(4.)
                        .flex_none()
                        .child(badge("仅本窗口", BadgeTone::Accent, t))
                        .when(plan.needs_theme, |r| {
                            r.child(badge("主题权限 · 1h", BadgeTone::Accent, t))
                        })
                        .when(review.replacing, |r| {
                            r.child(badge("替换当前工作区", BadgeTone::Danger, t))
                        }),
                ),
        )
        .when_some(meta.sha256, |card, hash| {
            card.child(consent_kv_row("SHA-256", hash, true, Some(t.text_dim), t))
        });

    let mut effects_card = inset_card(5., t)
        .border_color(if plan.needs_theme { t.accent } else { t.line })
        .child(
            div()
                .text_size(t.text_xs)
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.text_dim)
                .child("工作区影响范围"),
        );
    for (accent, text) in items {
        effects_card = effects_card.child(
            hstack(6.)
                .w_full()
                .items_start()
                .child(div().mt(px(5.)).flex_none().size(px(5.)).bg(if accent {
                    t.accent
                } else {
                    t.text_faint
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(t.text_sm)
                        .text_color(if accent { t.text } else { t.text_muted })
                        .child(text),
                ),
        );
    }
    effects_card = effects_card.child(
        div()
            .pt(px(4.))
            .border_t_1()
            .border_color(t.line)
            .text_size(t.text_xs)
            .text_color(t.text_faint)
            .child(safe_note),
    );

    div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(
            div()
                .id("plugins-effects")
                .role(Role::Group)
                .aria_label(label)
                .max_h(px(height + 24.))
                .overflow_y_scroll()
                .track_scroll(&page.list)
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(identity_card)
                .child(effects_card),
        )
        .child(
            div()
                .w_full()
                .pt(px(8.))
                .border_t_1()
                .border_color(t.line)
                .flex()
                .justify_end()
                .child(
                    action_button(
                        page,
                        Action::Confirm(plan.needs_theme),
                        "plugins-approve",
                        format!("{confirm} {}", plan.owner.id()),
                        ButtonStyle::new(ButtonVariant::Primary, ButtonSize::Md),
                        t,
                        cx,
                    )
                    .child(confirm),
                ),
        )
}

fn run_review(
    page: &Rc<Page>,
    review: &super::learning::Review,
    height: f32,
    t: ThemeTokens,
    cx: &Context<Desktop>,
) -> Div {
    use super::catalog::Purpose;
    let offer = &review.offer;
    let (purpose, scope) = match offer.purpose {
        Purpose::Notifications => (
            "通知预览",
            "仅在本窗运行一次已安装的命令，最多 10 秒。只显示插件原有通知，不提供媒体内容，不保存结果或更改画面。",
        ),
        Purpose::Compare => (
            "挑片 · Compare photos",
            "在本机运行一次比较命令，最多 10 秒。插件不接收照片或路径。仅比较所选目录内的照片。评分与筛选复制需另授标注权限，复制前确认目标。\nRun the command once, up to 10 seconds. No photos or paths are sent to the plugin. Ratings and filtered copies require annotations permission. Confirm the destination before copying.",
        ),
        Purpose::Highlights => (
            "高能片段 · Highlights",
            "运行一次插件命令以请求面板，最多 10 秒。命令不含影音或路径。无热度数据时保留普通进度条。\nRun the plugin command once to request a panel, up to 10 seconds. The command carries no media or paths.",
        ),
        Purpose::Study => (
            "媒体笔记 · Media notes",
            "运行一次插件命令以请求面板，最多 10 秒。命令不含笔记或影音。插入前请核对目标。\nRun the plugin command once to request a panel, up to 10 seconds. The command carries no notes or media. Review the destination before inserting.",
        ),
        Purpose::Minutes => (
            "本地影音纪要",
            "在本机确认向选定的笔记追加纪要，不会将笔记传给插件。",
        ),
        Purpose::ScriptCommand => (
            "脚本命令 · Script command",
            "仅在本窗沙箱中运行一次已签名核验的脚本命令。所有控件与权限由宿主统一门控，禁用、撤权或关窗立即失效。",
        ),
        Purpose::ScriptPanel => (
            "脚本面板 · Script panel",
            "在本窗挂载已签名核验的脚本面板，复用统一语义控件与读屏门控。仅授予本窗当前媒体代次权限，切媒、撤权或关窗立即销毁。",
        ),
    };
    let mut effects = vec![format!(
        "{}/{} · {purpose}",
        review.index + 1,
        page.snapshot.offers.len()
    )];
    let current_item = page.snapshot.current();
    if let Some(item) = current_item {
        effects.push(item.owner.id().to_owned());
        if let Some(id) = &item.detail {
            effects.push(id.clone());
        }
    }
    if !offer.command.is_empty() {
        effects.push(format!("声明标识 · {}", offer.command));
    }
    let mut consent_lines: Vec<String> = Vec::new();
    if let Some(item) = current_item
        && let Some(first_cap) = offer.required.first().copied()
    {
        let (target_zh, target_en) = match offer.purpose {
            Purpose::Notifications => (
                "当前窗口单次通知预览",
                "Single notification preview in this window",
            ),
            Purpose::Compare => ("当前已选本地照片目录", "Selected local photo folder"),
            Purpose::Highlights => (
                "当前资料库影音的高能片段",
                "Highlights for current library media",
            ),
            Purpose::Study => (
                "当前资料库影音的学习笔记",
                "Study notes for current library media",
            ),
            Purpose::Minutes => (
                "当前资料库影音的选定通用笔记",
                "Selected general note for current media",
            ),
            Purpose::ScriptCommand => (
                "当前窗口单次已核验脚本命令",
                "Single verified script command in this window",
            ),
            Purpose::ScriptPanel => (
                "当前窗口已核验脚本面板",
                "Verified script panel in this window",
            ),
        };
        let req = super::consent::ConsentRequest::local_user(
            item.owner.id(),
            iris_plugin_host::grants::Access::local(
                first_cap,
                iris_plugin_host::grants::Requester::User,
                1,
                1,
            ),
            target_zh,
            target_en,
        );
        if let Ok(dialog) = super::consent::ConsentDialog::present(&req) {
            consent_lines.extend(dialog.lines().iter().cloned());
            effects.extend(dialog.lines().iter().cloned());
        }
    }
    if let Some(reason) = review.blocked {
        effects.push(reason.to_owned());
    } else {
        effects.push(scope.to_owned());
        effects.push("仅替换此窗口前一次功能授权。切换媒体或关窗时撤销。".to_owned());
        if offer.purpose != Purpose::Notifications {
            effects.push("授权最长一小时，可在插件中心提前撤销。".to_owned());
        }
        let names = offer
            .required
            .iter()
            .map(|&cap| permission_name(cap))
            .collect::<Vec<_>>()
            .join("、");
        effects.push(format!("必要权限 · {names}"));
        if review.optional.contains(&Capability::ReadMediaAudio) {
            effects.push("将读取播放状态。每次点击最多分析 15 秒本地音频，不上传。".to_owned());
        }
    }
    let label = effects.join("\n");

    let meta = DetailMeta::parse(current_item.and_then(|item| item.detail.as_deref()));
    let has_outbound = offer
        .required
        .iter()
        .chain(&review.optional)
        .any(|&cap| consent::is_outbound(cap));

    let offer_card = inset_card(6., t)
        .child(
            hbetween(8.)
                .w_full()
                .flex_wrap()
                .gap_y(px(4.))
                .child(
                    hstack(6.)
                        .flex_1()
                        .min_w_0()
                        .child(badge(
                            format!("{}/{}", review.index + 1, page.snapshot.offers.len()),
                            BadgeTone::Accent,
                            t,
                        ))
                        .child(
                            ellipsis_text(purpose)
                                .font_weight(FontWeight::MEDIUM)
                                .text_size(t.text_md)
                                .text_color(t.text),
                        ),
                )
                .child(
                    hstack(4.)
                        .flex_none()
                        .when_some(current_item, |r, item| {
                            r.child(badge(item.owner.id().to_owned(), BadgeTone::Neutral, t))
                        })
                        .when(!offer.command.is_empty(), |r| {
                            r.child(badge(offer.command.clone(), BadgeTone::Muted, t))
                        }),
                ),
        )
        .when_some(meta.sha256, |card, hash| {
            card.child(consent_kv_row("SHA-256", hash, true, Some(t.text_dim), t))
        });

    let mut content_cards = vstack(8.).w_full().child(offer_card);

    if !consent_lines.is_empty() {
        let mut disclosure = inset_card(4., t)
            .border_color(if has_outbound { t.danger } else { t.line })
            .child(
                hbetween(6.)
                    .w_full()
                    .child(
                        div()
                            .text_size(t.text_xs)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text_dim)
                            .child("授权主体与数据流向"),
                    )
                    .child(if has_outbound {
                        badge("含外发能力", BadgeTone::Danger, t)
                    } else {
                        badge("仅限本机 · 零外发", BadgeTone::Neutral, t)
                    }),
            );
        for line in &consent_lines {
            if let Some((k, v)) = line.split_once(" · ") {
                disclosure = disclosure.child(consent_kv_row(k, v, false, None, t));
            } else {
                disclosure = disclosure.child(
                    div()
                        .text_size(t.text_xs)
                        .text_color(t.text_muted)
                        .child(line.clone()),
                );
            }
        }
        content_cards = content_cards.child(disclosure);
    }

    if let Some(reason) = review.blocked {
        content_cards = content_cards.child(
            inset_card(4., t)
                .border_color(t.danger)
                .bg(t.danger_tint)
                .child(
                    hstack(6.)
                        .child(div().flex_none().size(px(6.)).bg(t.danger))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(t.text_sm)
                                .text_color(t.danger)
                                .child(reason),
                        ),
                ),
        );
    } else {
        let mut req_pills = div().w_full().flex().flex_wrap().items_center().gap(px(4.));
        req_pills = req_pills.child(
            div()
                .flex_none()
                .text_size(t.text_xs)
                .text_color(t.text_faint)
                .mr(px(2.))
                .child("必要权限"),
        );
        for &cap in &offer.required {
            let tone = if consent::is_outbound(cap) {
                BadgeTone::Danger
            } else if is_sensitive_capability(cap) {
                BadgeTone::Accent
            } else {
                BadgeTone::Neutral
            };
            req_pills = req_pills.child(badge(permission_name(cap), tone, t));
        }
        let mut scope_card = inset_card(6., t)
            .child(
                div()
                    .text_size(t.text_sm)
                    .text_color(t.text_muted)
                    .child(scope),
            )
            .child(req_pills)
            .child(
                div()
                    .pt(px(4.))
                    .border_t_1()
                    .border_color(t.line)
                    .text_size(t.text_xs)
                    .text_color(t.text_faint)
                    .child(if offer.purpose != Purpose::Notifications {
                        "仅替换此窗口前一次功能授权。切换媒体或关窗时撤销；授权最长一小时，可在插件中心提前撤销。"
                    } else {
                        "仅替换此窗口前一次功能授权。切换媒体或关窗时撤销。"
                    }),
            );
        if review.optional.contains(&Capability::ReadMediaAudio) {
            scope_card = scope_card.border_color(t.accent).child(
                div()
                    .px(px(8.))
                    .py(px(5.))
                    .rounded(t.r_sm)
                    .bg(t.accent_tint)
                    .border_1()
                    .border_color(t.accent)
                    .text_size(t.text_xs)
                    .text_color(t.text)
                    .child("将读取播放状态。每次点击最多分析 15 秒本地音频，不上传。"),
            );
        }
        content_cards = content_cards.child(scope_card);
    }

    let mut left_actions = div().flex().flex_wrap().items_center().gap(px(6.));
    if page.snapshot.offers.len() > 1 {
        left_actions = left_actions.child(
            action_button(
                page,
                Action::NextRun,
                "plugins-run-next",
                "查看下一项功能",
                ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Sm),
                t,
                cx,
            )
            .child("下一项")
            .child(icons::render(Glyph::Next, IconSize::Sm, t.text_dim, t)),
        );
    }
    if review.blocked.is_none() {
        for (i, &cap) in offer
            .optional
            .iter()
            .enumerate()
            .filter(|(_, cap)| review.supports(**cap))
        {
            let checked = review.optional.contains(&cap);
            // Keep exact "+ {perm}" / "✓ {perm}" label required by UIA probes.
            let opt_label = format!(
                "{} {}",
                if checked { "✓" } else { "+" },
                permission_name(cap)
            );
            left_actions = left_actions.child(
                action_button(
                    page,
                    Action::Optional(cap),
                    format!("plugins-run-option-{i}"),
                    opt_label.clone(),
                    ButtonStyle::new(ButtonVariant::Chip, ButtonSize::Sm).selected(checked),
                    t,
                    cx,
                )
                .aria_selected(checked)
                .child(opt_label),
            );
        }
    }

    let approve_btn = review.blocked.is_none().then(|| {
        let confirm = match offer.purpose {
            Purpose::Notifications => "同意并预览一次",
            Purpose::ScriptCommand => "同意并运行脚本",
            Purpose::ScriptPanel => "同意并挂载面板",
            _ => "同意并打开",
        };
        action_button(
            page,
            Action::ApproveRun,
            "plugins-run-approve",
            confirm,
            ButtonStyle::new(ButtonVariant::Primary, ButtonSize::Md),
            t,
            cx,
        )
        .child(confirm)
    });

    div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(
            div()
                .id("plugins-run-effects")
                .role(Role::Group)
                .aria_label(label)
                .max_h(px(height))
                .overflow_y_scroll()
                .track_scroll(&page.list)
                .child(content_cards),
        )
        .child(
            hbetween(8.)
                .w_full()
                .flex_wrap()
                .gap_y(px(6.))
                .pt(px(8.))
                .border_t_1()
                .border_color(t.line)
                .child(left_actions)
                .when_some(approve_btn, |bar, btn| bar.child(btn)),
        )
}

fn install_summary_cards(summary: &str, destructive: bool, t: ThemeTokens) -> Div {
    let mut lines = summary.lines();
    let Some(first) = lines.next() else {
        return div();
    };
    let head_parts: Vec<&str> = first.split(" · ").collect();
    let title_text = head_parts.first().copied().unwrap_or(first).to_owned();

    let mut head_badges = div().flex().flex_wrap().items_center().gap(px(4.));
    for part in head_parts.iter().skip(1) {
        let tone = if *part == "已固定" {
            BadgeTone::Accent
        } else {
            BadgeTone::Neutral
        };
        head_badges = head_badges.child(badge((*part).to_owned(), tone, t));
    }

    let mut identity_card = inset_card(6., t)
        .border_color(if destructive { t.danger } else { t.accent })
        .child(
            hbetween(8.)
                .w_full()
                .flex_wrap()
                .gap_y(px(4.))
                .child(
                    hstack(6.)
                        .flex_1()
                        .min_w_0()
                        .child(div().flex_none().size(px(6.)).bg(if destructive {
                            t.danger
                        } else {
                            t.accent
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_weight(FontWeight::MEDIUM)
                                .text_size(t.text_md)
                                .text_color(if destructive { t.danger } else { t.text })
                                .child(title_text),
                        ),
                )
                .child(head_badges),
        );

    let mut risk_notes: Vec<(&str, bool)> = Vec::new();
    let mut perm_lines: Vec<(&str, &str)> = Vec::new();
    let mut footer_notes: Vec<&str> = Vec::new();

    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((key, val)) = trimmed.split_once(" · ") {
            match key {
                "公钥 SHA-256" | "包 SHA-256" => {
                    identity_card =
                        identity_card.child(consent_kv_row(key, val, true, Some(t.text_dim), t));
                }
                "来源" | "社区来源" | "已核来源" => {
                    identity_card =
                        identity_card.child(consent_kv_row(key, val, true, Some(t.text), t));
                }
                "声明权限" | "新增权限" | "移除权限" | "声明变化" | "可选依赖" =>
                {
                    perm_lines.push((key, val));
                }
                _ => {
                    identity_card =
                        identity_card.child(consent_kv_row(key, val, false, Some(t.text_muted), t));
                }
            }
        } else if trimmed.starts_with("审批时间") || trimmed.starts_with("宿主 ") {
            identity_card = identity_card.child(
                div()
                    .font_family(t.font_mono)
                    .text_size(t.text_xs)
                    .text_color(t.text_dim)
                    .child(trimmed.to_owned()),
            );
        } else if trimmed == "来源未核验"
            || trimmed.contains("永久阻止")
            || trimmed.contains("无法核验当前版本")
            || trimmed.contains("移除此资料")
        {
            risk_notes.push((trimmed, true));
        } else if trimmed.contains("未联网")
            || trimmed.contains("安装不会")
            || trimmed.contains("确认后会停止")
            || trimmed.contains("退出程序后")
        {
            footer_notes.push(trimmed);
        } else {
            risk_notes.push((trimmed, false));
        }
    }

    let mut stack = vstack(8.).w_full().child(identity_card);

    if !perm_lines.is_empty() {
        let mut perm_card = inset_card(6., t);
        let has_added = perm_lines
            .iter()
            .any(|(k, _)| *k == "新增权限" || *k == "声明变化");
        if has_added {
            perm_card = perm_card.border_color(t.accent);
        }
        for (key, val) in perm_lines {
            if matches!(key, "声明权限" | "新增权限" | "移除权限") {
                let mut pills = div().w_full().flex().flex_wrap().items_center().gap(px(4.));
                pills = pills.child(
                    div()
                        .flex_none()
                        .text_size(t.text_xs)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if key == "新增权限" {
                            t.danger
                        } else {
                            t.text_dim
                        })
                        .mr(px(2.))
                        .child(key.to_owned()),
                );
                if val == "无" {
                    pills = pills.child(badge("无", BadgeTone::Muted, t));
                } else {
                    let tone = match key {
                        "新增权限" => BadgeTone::Danger,
                        "移除权限" => BadgeTone::Muted,
                        _ => BadgeTone::Neutral,
                    };
                    for item in val.split('、') {
                        pills = pills.child(badge(item.to_owned(), tone, t));
                    }
                }
                perm_card = perm_card.child(pills);
            } else {
                let color = if key == "声明变化" {
                    Some(t.accent)
                } else {
                    Some(t.text_muted)
                };
                perm_card = perm_card.child(consent_kv_row(key, val, false, color, t));
            }
        }
        stack = stack.child(perm_card);
    }

    if !risk_notes.is_empty() {
        let any_danger = risk_notes.iter().any(|(_, d)| *d) || destructive;
        let mut note_card = inset_card(4., t)
            .border_color(if any_danger { t.danger } else { t.line })
            .bg(if any_danger { t.danger_tint } else { t.bg });
        for (text, is_danger) in risk_notes {
            note_card = note_card.child(
                div()
                    .text_size(t.text_sm)
                    .text_color(if is_danger { t.danger } else { t.text_muted })
                    .child(text.to_owned()),
            );
        }
        stack = stack.child(note_card);
    }

    if !footer_notes.is_empty() {
        let mut footer = vstack(3.)
            .w_full()
            .px(px(10.))
            .py(px(6.))
            .rounded(t.r_sm)
            .bg(t.bg)
            .border_1()
            .border_color(t.line);
        for note in footer_notes {
            footer = footer.child(
                div()
                    .text_size(t.text_xs)
                    .text_color(t.text_faint)
                    .child(note.to_owned()),
            );
        }
        stack = stack.child(footer);
    }

    stack
}

impl Desktop {
    pub(in crate::ui) fn plugins_overlay(
        &self,
        panel: &Panel,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        // Security invariant: Plugin Center and all consent/install prompts
        // strictly use host `self.appearance` (never plugin workspace overrides).
        let t = self.appearance.tokens();
        let page = &panel.page;
        let data = &page.snapshot;
        let live = self
            .plugin_owner()
            .read(cx)
            .current(profile(self.mode), data);
        let size = window.viewport_size();
        let width = (f32::from(size.width) - 24.).clamp(300., (720. * t.ui_scale).min(780.));
        let height = (f32::from(size.height) - 216.).clamp(110., 320.);
        let height = if page.has(Action::ReviewPackage) {
            let controls = if width < 360. && data.current().is_some() {
                84.
            } else if width < 560. && data.current().is_some() {
                56.
            } else {
                34.
            };
            (height - controls).max(76.)
        } else {
            height
        };
        #[cfg(feature = "devtools")]
        let height = if page.has(Action::ReviewInstall) {
            (height - 34.).max(76.)
        } else {
            height
        };
        let browse = if data.directory.is_some() {
            "重新选择"
        } else {
            "本地目录"
        };
        let notification = matches!(page.readout, Some(Readout::Notification(..)));
        let (title, mode_badge) = if live && matches!(page.readout, Some(Readout::Bundled(_))) {
            ("随附包核验", Some(("只读核验", BadgeTone::Neutral)))
        } else if live && notification {
            (
                self.waiting_panel_title().unwrap_or("插件通知预览"),
                Some(("单次预览", BadgeTone::Accent)),
            )
        } else if live && page.run.is_some() {
            ("本窗功能和权限", Some(("权限审核", BadgeTone::Accent)))
        } else if live && page.review.is_some() {
            ("确认工作区影响", Some(("工作区确认", BadgeTone::Accent)))
        } else if data.examples {
            ("隔离示例", Some(("示例沙箱", BadgeTone::Accent)))
        } else if live && data.directory.is_some() {
            ("本地目录", Some(("只读目录", BadgeTone::Neutral)))
        } else {
            ("插件中心", Some(("本机资料", BadgeTone::Muted)))
        };
        let destructive_confirm = live
            && panel
                .install
                .as_ref()
                .is_some_and(|confirmation| confirmation.destructive);
        let (title, mode_badge) = if live && let Some(confirmation) = &panel.install {
            (
                confirmation.title,
                Some((
                    if confirmation.destructive {
                        "不可撤销/停止运行"
                    } else {
                        "离线签名核验"
                    },
                    if confirmation.destructive {
                        BadgeTone::Danger
                    } else {
                        BadgeTone::Accent
                    },
                )),
            )
        } else {
            (title, mode_badge)
        };
        let (refresh, refresh_name) = if live && matches!(page.readout, Some(Readout::Bundled(_))) {
            ("返回", "返回插件列表")
        } else if live && let Some(Readout::Notification(_, running)) = &page.readout {
            if *running {
                ("取消", "取消执行并返回插件列表")
            } else {
                ("返回", "返回插件列表")
            }
        } else if live && page.reviewing() {
            ("取消", "取消并返回插件列表")
        } else if live && data.directory.is_some() {
            ("返回", "返回安装列表")
        } else {
            ("刷新", "刷新插件状态")
        };

        let mut header_actions = hstack(6.).flex_none();
        if live
            && data.allows_local()
            && !data.examples
            && !page.reviewing()
            && panel.loading.is_none()
        {
            header_actions = header_actions.child(
                action_button(
                    page,
                    Action::Browse,
                    "plugins-browse",
                    "选择本地插件目录 JSON 文件",
                    ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Sm),
                    t,
                    cx,
                )
                .child(icons::render(
                    Glyph::FolderOpen,
                    IconSize::Sm,
                    t.text_dim,
                    t,
                ))
                .child(browse),
            );
        }
        #[cfg(feature = "devtools")]
        if live && data.allows_local() && !page.reviewing() && panel.loading.is_none() {
            let label = if data.examples {
                "退出示例"
            } else {
                "隔离示例"
            };
            header_actions = header_actions.child(
                action_button(
                    page,
                    Action::Examples,
                    "plugins-examples",
                    label,
                    ButtonStyle::new(ButtonVariant::Chip, ButtonSize::Sm).selected(data.examples),
                    t,
                    cx,
                )
                .child(label),
            );
        }
        if panel.loading.is_none() {
            let mut btn = action_button(
                page,
                Action::Refresh,
                "plugins-refresh",
                refresh_name,
                ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Sm),
                t,
                cx,
            );
            if refresh == "刷新" {
                btn = btn.child(icons::render(Glyph::Refresh, IconSize::Sm, t.text_dim, t));
            }
            header_actions = header_actions.child(btn.child(refresh));
        }
        header_actions = header_actions.child(
            action_button(
                page,
                Action::Close,
                "plugins-close",
                "关闭插件中心",
                ButtonStyle::new(ButtonVariant::Ghost, ButtonSize::Sm),
                t,
                cx,
            )
            .child(icons::render(Glyph::Close, IconSize::Sm, t.text_dim, t))
            .child("关闭"),
        );

        let header = div()
            .w_full()
            .flex_none()
            .px(px(14.))
            .py(t.sp_2)
            .bg(t.bg)
            .border_b_1()
            .border_color(t.line)
            .flex()
            .items_center()
            .justify_between()
            .gap(t.sp_2)
            .child(
                hstack(8.)
                    .flex_1()
                    .min_w_0()
                    .child(div().flex_none().size(px(6.)).bg(if destructive_confirm {
                        t.danger
                    } else {
                        t.accent
                    }))
                    .child(
                        ellipsis_text(title)
                            .font_weight(FontWeight::MEDIUM)
                            .text_size(t.text_lg)
                            .text_color(t.text),
                    )
                    .when_some(mode_badge, |r, (label, tone)| {
                        r.child(badge(label, tone, t))
                    }),
            )
            .child(header_actions);

        let is_accent_modal = live
            && (page.review.is_some()
                || page.run.is_some()
                || (page.reviewing() && !destructive_confirm));
        let mut dialog = div()
            .id(&page.handles[0].1)
            .role(Role::Dialog)
            .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
            .aria_label(title)
            .w(px(width))
            .max_h(px((f32::from(size.height) - 20.).max(180.)))
            .flex()
            .flex_col()
            .rounded(t.r_lg)
            .border_1()
            .border_color(if destructive_confirm {
                t.danger
            } else if is_accent_modal {
                t.accent
            } else {
                t.line_strong
            })
            .bg(t.surface)
            .shadow(t.elevation_shadow())
            .overflow_hidden()
            .font_family(t.font_ui)
            .text_color(t.text)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(header);

        let mut body = vstack(10.).w_full().flex_1().min_h_0().p(px(14.));
        let mut footer_status: Option<Stateful<Div>> = None;

        if let Some(loading) = &panel.loading {
            body = body.child(status(
                "plugins-loading",
                loading.label,
                BannerTone::Accent,
                t,
            ));
        } else if !live {
            body = body.child(status(
                "plugins-stale",
                "插件或权限已变化。请刷新后再操作。",
                BannerTone::Danger,
                t,
            ));
        } else if let Some(review) = &page.review {
            body = body.child(review_panel(page, review, height, t, cx));
        } else if let Some(run) = &page.run {
            body = body.child(run_review(page, run, height, t, cx));
        } else if let Some(Readout::Bundled(details)) = &page.readout {
            body = body.child(offline::bundled::report(page, details, height, t));
        } else if let Some(Readout::Notification(text, _)) = &page.readout {
            body = body.child(
                div()
                    .id("plugins-notification")
                    .accessibility_id("plugins-notification")
                    .role(Role::Status)
                    .aria_label(text.clone())
                    .max_h(px(height))
                    .overflow_y_scroll()
                    .track_scroll(&page.list)
                    .p(px(12.))
                    .rounded(t.r_md)
                    .bg(t.bg)
                    .border_1()
                    .border_color(t.line)
                    .text_size(t.text_sm)
                    .text_color(t.text)
                    .child(text.clone()),
            );
        } else if page.reviewing() {
            if let Some(confirmation) = &panel.install {
                let summary = confirmation.summary.clone();
                let confirm_variant = if confirmation.destructive {
                    ButtonVariant::Danger
                } else {
                    ButtonVariant::Primary
                };
                body = body
                    .child(
                        div()
                            .id("plugins-install-summary")
                            .role(Role::Group)
                            .aria_label(summary.clone())
                            .max_h(px(height))
                            .overflow_y_scroll()
                            .track_scroll(&page.list)
                            .child(install_summary_cards(&summary, confirmation.destructive, t)),
                    )
                    .child(
                        div()
                            .w_full()
                            .pt(px(8.))
                            .border_t_1()
                            .border_color(t.line)
                            .flex()
                            .justify_end()
                            .child(
                                action_button(
                                    page,
                                    Action::ApproveInstall,
                                    "plugins-install-confirm",
                                    format!("{}，{}", confirmation.title, confirmation.confirm),
                                    ButtonStyle::new(confirm_variant, ButtonSize::Md),
                                    t,
                                    cx,
                                )
                                .child(confirmation.confirm),
                            ),
                    );
            }
        } else {
            if page.has(Action::ReviewPackage) {
                let mut bar = div()
                    .w_full()
                    .flex_none()
                    .px(px(14.))
                    .py(px(7.))
                    .bg(t.bg)
                    .border_b_1()
                    .border_color(t.line)
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        action_button(
                            page,
                            Action::ReviewPackage,
                            "plugins-offline-open",
                            "选择离线插件包，核验独立签名审批后再确认安装或更新",
                            ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Sm),
                            t,
                            cx,
                        )
                        .child(icons::render(Glyph::Plus, IconSize::Sm, t.text_dim, t))
                        .child("安装离线包…"),
                    )
                    .child(
                        action_button(
                            page,
                            Action::InspectBundled,
                            "plugins-bundle-inspect",
                            "核验随附包，查看来源和权限状态，不安装或运行插件",
                            ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Sm),
                            t,
                            cx,
                        )
                        .child(icons::render(Glyph::Check, IconSize::Sm, t.text_dim, t))
                        .child("核验随附包"),
                    );
                if let Some(item) = data.current() {
                    bar = bar
                        .child(dock_sep(t))
                        .child(
                            action_button(
                                page,
                                Action::ReviewPin,
                                "plugins-offline-pin",
                                format!("{} · 版本固定…", item.owner.id()),
                                ButtonStyle::new(ButtonVariant::Chip, ButtonSize::Sm),
                                t,
                                cx,
                            )
                            .child(icons::render(Glyph::Pin, IconSize::Sm, t.text_dim, t))
                            .child("版本固定…"),
                        )
                        .child(
                            action_button(
                                page,
                                Action::ReviewUninstall,
                                "plugins-offline-remove",
                                format!("{} · 卸载…", item.owner.id()),
                                ButtonStyle::new(ButtonVariant::Danger, ButtonSize::Sm),
                                t,
                                cx,
                            )
                            .child("卸载…"),
                        )
                        .child(
                            action_button(
                                page,
                                Action::ReviewRevocation,
                                "plugins-offline-revoke",
                                format!("{} · 撤销信任…", item.owner.id()),
                                ButtonStyle::new(ButtonVariant::Danger, ButtonSize::Sm),
                                t,
                                cx,
                            )
                            .child("撤销信任…"),
                        );
                }
                dialog = dialog.child(bar);
            }
            #[cfg(feature = "devtools")]
            if page.has(Action::ReviewInstall) {
                dialog = dialog.child(
                    div()
                        .w_full()
                        .flex_none()
                        .px(px(14.))
                        .py(px(7.))
                        .bg(t.bg)
                        .border_b_1()
                        .border_color(t.line)
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            action_button(
                                page,
                                Action::ReviewInstall,
                                "plugins-install-review",
                                "核验本测试资料的离线包和独立公钥",
                                ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Sm),
                                t,
                                cx,
                            )
                            .child(icons::render(Glyph::Check, IconSize::Sm, t.text_dim, t))
                            .child("核验测试包…"),
                        )
                        .when(page.has(Action::RevokeInstall), |row| {
                            row.child(
                                action_button(
                                    page,
                                    Action::RevokeInstall,
                                    "plugins-install-revoke",
                                    format!(
                                        "撤销 {} 当前测试版的信任，停止此资料全部窗口的相关调用",
                                        data.current().map_or("", |item| item.owner.id())
                                    ),
                                    ButtonStyle::new(ButtonVariant::Danger, ButtonSize::Sm),
                                    t,
                                    cx,
                                )
                                .child("撤销此版本信任"),
                            )
                        }),
                );
            }
            if data.can_filter() {
                let tag_active = data.filters.tag != Tag::All;
                let status_active = data.filters.status != Status::All;
                let tag = format!("标签 · {}", data.filters.tag.label());
                let state = format!("状态 · {}", data.filters.status.label());
                body = body.child(
                    hbetween(8.)
                        .w_full()
                        .flex_wrap()
                        .gap_y(px(6.))
                        .child(
                            hstack(6.)
                                .flex_wrap()
                                .child(
                                    action_button(
                                        page,
                                        Action::Tag,
                                        "plugins-tag",
                                        format!("{tag}，切换标签"),
                                        ButtonStyle::new(ButtonVariant::Chip, ButtonSize::Sm)
                                            .selected(tag_active),
                                        t,
                                        cx,
                                    )
                                    .child(icons::render(
                                        Glyph::Sliders,
                                        IconSize::Sm,
                                        if tag_active { t.accent } else { t.text_dim },
                                        t,
                                    ))
                                    .child(tag),
                                )
                                .child(
                                    action_button(
                                        page,
                                        Action::Status,
                                        "plugins-status",
                                        format!("{state}，切换状态"),
                                        ButtonStyle::new(ButtonVariant::Chip, ButtonSize::Sm)
                                            .selected(status_active),
                                        t,
                                        cx,
                                    )
                                    .child(state),
                                ),
                        )
                        .child(badge(
                            format!("{} 项", data.items.len()),
                            BadgeTone::Neutral,
                            t,
                        )),
                );
            }
            if let Some(empty) = data.empty_message() {
                body = body.child(
                    div()
                        .id("plugins-empty")
                        .accessibility_id("plugins-empty")
                        .role(Role::Status)
                        .aria_label(empty)
                        .w_full()
                        .py(px(22.))
                        .px(px(16.))
                        .rounded(t.r_md)
                        .bg(t.bg)
                        .border_1()
                        .border_color(t.line)
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .size(px(36.))
                                .rounded(t.r_md)
                                .bg(t.surface)
                                .border_1()
                                .border_color(t.line)
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(icons::render(Glyph::Puzzle, IconSize::Md, t.text_dim, t)),
                        )
                        .child(
                            div()
                                .text_size(t.text_sm)
                                .text_color(t.text_muted)
                                .text_center()
                                .child(empty),
                        ),
                );
            } else {
                body = body.child(
                    div()
                        .flex()
                        .gap(px(12.))
                        .h(px(height))
                        .child(listing(page, t, cx))
                        .child(details(page, t, cx)),
                );
            }

            let footer_node = if let Some(message) = page.message {
                let tone = if message.contains("无法")
                    || message.contains("未执行")
                    || message.contains("失败")
                    || message.contains("拒绝")
                    || message.contains("撤销")
                {
                    BannerTone::Danger
                } else {
                    BannerTone::Accent
                };
                Some(status("plugins-message", message, tone, t))
            } else if data.examples {
                Some(status(
                    "plugins-example-note",
                    "仅本窗口的内嵌示例，不读取安装记录。",
                    BannerTone::Accent,
                    t,
                ))
            } else if data.directory.is_some() {
                Some(status(
                    "plugins-discovery",
                    "目录仅供查找，权限提示不代表安装包声明或已授权。",
                    BannerTone::Info,
                    t,
                ))
            } else if data
                .current()
                .is_some_and(|item| item.status == Status::Unverified)
            {
                Some(status(
                    "plugins-unverified",
                    "仅显示本机安装记录，没有运行插件。",
                    BannerTone::Danger,
                    t,
                ))
            } else if data.current().is_some() {
                Some(status(
                    "plugins-scope",
                    "撤销和停用影响这份资料的所有窗口和调用方，不会卸载插件。",
                    BannerTone::Info,
                    t,
                ))
            } else {
                None
            };
            footer_status = footer_node;
        }

        dialog = dialog.child(body);
        if let Some(footer_node) = footer_status {
            dialog = dialog.child(
                div()
                    .w_full()
                    .flex_none()
                    .px(px(14.))
                    .py(px(8.))
                    .bg(t.bg)
                    .border_t_1()
                    .border_color(t.line)
                    .child(footer_node),
            );
        }

        modal_backdrop("plugins-backdrop", px(0.), t).child(dialog)
    }
}
