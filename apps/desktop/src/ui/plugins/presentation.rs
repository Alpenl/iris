//! Every control uses the player's command button and a handle owned by one
//! page. Permission labels are host copy, never text supplied by a plugin.
//! Host-controlled plugin management and consent dialogs always render with
//! host `self.appearance` tokens (never a plugin workspace theme override).
use super::{
    Action, Change, Desktop, Grant, PAGE_SIZE, Page, Panel, Readout, Status, catalog::Tag,
    command_button, consent, offline, profile,
};
use crate::ui::kit::{
    self, BannerTone, ButtonSize, ButtonStyle, ButtonVariant, Glyph, IconSize, ThemeTokens,
    active_accent_bar, ellipsis_text, facts, hbetween, hstack, icons, style_button, vstack,
};
use gpui::{
    Context, Div, FontWeight, Role, ScrollHandle, SharedString, Stateful, div, prelude::*, px,
    relative, rgba,
};
use iris_plugin_host::Capability;
use std::rc::Rc;

pub(in crate::ui) fn capability_id(capability: Capability) -> &'static str {
    use Capability::*;
    match capability {
        ReadState => "read_state",
        ControlPlayback => "control_playback",
        MediaSource => "media_source",
        UrlResolver => "url_resolver",
        MediaEnhance => "media_enhance",
        Annotations => "annotations",
        Secrets => "secrets",
        Notifications => "notifications",
        UiSidebar => "ui_sidebar",
        UiDockPanel => "ui_dock_panel",
        UiTextChanges => "ui_text_changes",
        InsertVideoFrame => "insert_video_frame",
        ReadSubtitleCue => "read_subtitle_cue",
        TranscribeAudio => "transcribe_audio",
        ReadMediaAudio => "read_media_audio",
        ReadSelectedResource => "read_selected_resource",
        ReadLocalFiles => "read_local_files",
        UiStatus => "ui_status",
        UiOverlay => "ui_overlay",
        UiToolbar => "ui_toolbar",
        UiModal => "ui_modal",
        UiTheme => "ui_theme",
        NetHttp => "net_http",
        UploadSelection => "upload_selection",
        NetWs => "net_ws",
        NetTcp => "net_tcp",
        ReadChapters => "read_chapters",
        SubtitleTranslate => "subtitle_translate",
    }
}

pub(in crate::ui) fn parse_capability_id(id: &str) -> Option<Capability> {
    use Capability::*;
    Some(match id {
        "read_state" => ReadState,
        "control_playback" => ControlPlayback,
        "media_source" => MediaSource,
        "url_resolver" => UrlResolver,
        "media_enhance" => MediaEnhance,
        "annotations" => Annotations,
        "secrets" => Secrets,
        "notifications" => Notifications,
        "ui_sidebar" => UiSidebar,
        "ui_dock_panel" => UiDockPanel,
        "ui_text_changes" => UiTextChanges,
        "insert_video_frame" => InsertVideoFrame,
        "read_subtitle_cue" => ReadSubtitleCue,
        "transcribe_audio" => TranscribeAudio,
        "read_media_audio" => ReadMediaAudio,
        "read_selected_resource" => ReadSelectedResource,
        "read_local_files" => ReadLocalFiles,
        "ui_status" => UiStatus,
        "ui_overlay" => UiOverlay,
        "ui_toolbar" => UiToolbar,
        "ui_modal" => UiModal,
        "ui_theme" => UiTheme,
        "net_http" => NetHttp,
        "upload_selection" => UploadSelection,
        "net_ws" => NetWs,
        "net_tcp" => NetTcp,
        "read_chapters" => ReadChapters,
        "subtitle_translate" => SubtitleTranslate,
        _ => return None,
    })
}

pub(in crate::ui) fn permission_label(capability: Capability, english: bool) -> &'static str {
    use Capability::*;
    match (capability, english) {
        (ReadState, false) => "读取播放状态",
        (ReadState, true) => "Read playback state",
        (ControlPlayback, false) => "控制播放和窗口",
        (ControlPlayback, true) => "Control playback and window",
        (MediaSource, false) => "提供媒体来源",
        (MediaSource, true) => "Provide media sources",
        (UrlResolver, false) => "解析媒体链接",
        (UrlResolver, true) => "Resolve media URLs",
        (MediaEnhance, false) => "补充媒体信息",
        (MediaEnhance, true) => "Enhance media metadata",
        (Annotations, false) => "管理标注",
        (Annotations, true) => "Manage annotations",
        (Secrets, false) => "使用凭据存储",
        (Secrets, true) => "Use credential storage",
        (Notifications, false) => "发送通知",
        (Notifications, true) => "Send notifications",
        (UiSidebar, false) => "显示侧栏",
        (UiSidebar, true) => "Show sidebar panel",
        (UiDockPanel, false) => "显示停靠面板",
        (UiDockPanel, true) => "Show dock panel",
        (UiTextChanges, false) => "接收文本变更",
        (UiTextChanges, true) => "Receive text changes",
        (InsertVideoFrame, false) => "插入视频帧",
        (InsertVideoFrame, true) => "Insert video frames",
        (ReadSubtitleCue, false) => "读取字幕片段",
        (ReadSubtitleCue, true) => "Read subtitle cues",
        (TranscribeAudio, false) => "转写音频",
        (TranscribeAudio, true) => "Transcribe audio",
        (ReadMediaAudio, false) => "读取媒体音频片段",
        (ReadMediaAudio, true) => "Read media audio clips",
        (ReadSelectedResource, false) => "按需读取本次选中的资源片段",
        (ReadSelectedResource, true) => "Read selected resource slices",
        (ReadLocalFiles, false) => "读取指定本地文件",
        (ReadLocalFiles, true) => "Read selected local files",
        (UiStatus, false) => "显示状态项",
        (UiStatus, true) => "Show status items",
        (UiOverlay, false) => "叠加画面",
        (UiOverlay, true) => "Draw video overlay",
        (UiToolbar, false) => "显示工具栏按钮",
        (UiToolbar, true) => "Show toolbar buttons",
        (UiModal, false) => "显示对话框",
        (UiModal, true) => "Show modal dialogs",
        (UiTheme, false) => "更改主题",
        (UiTheme, true) => "Change theme",
        (NetHttp, false) => "发送 HTTP 请求",
        (NetHttp, true) => "Send HTTP requests",
        (UploadSelection, false) => "上传所选内容",
        (UploadSelection, true) => "Upload selected content",
        (NetWs, false) => "连接 WebSocket",
        (NetWs, true) => "Open WebSocket connections",
        (NetTcp, false) => "建立 TCP 连接",
        (NetTcp, true) => "Open TCP connections",
        (ReadChapters, false) => "读取章节",
        (ReadChapters, true) => "Read chapters",
        (SubtitleTranslate, false) => "发送字幕进行翻译",
        (SubtitleTranslate, true) => "Send subtitles for translation",
    }
}

pub(super) fn permission_name(capability: Capability) -> &'static str {
    permission_label(capability, false)
}

pub(super) fn is_sensitive_capability(capability: Capability) -> bool {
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

/// What sets a permission apart from ordinary ones, and whether it sends
/// anything out.
pub(in crate::ui) fn permission_risk(
    capability: Capability,
    english: bool,
) -> Option<(&'static str, bool)> {
    if consent::is_outbound(capability) {
        Some((if english { "Outbound" } else { "外发" }, true))
    } else if is_sensitive_capability(capability) {
        Some((if english { "Sensitive" } else { "敏感" }, false))
    } else {
        None
    }
}

fn risk(capability: Capability) -> Option<(&'static str, bool)> {
    permission_risk(capability, false)
}

pub(super) struct DetailMeta<'a> {
    pub(super) version: Option<&'a str>,
    pub(super) api: Option<&'a str>,
    pub(super) pinned: bool,
    pub(super) suspended: bool,
    pub(super) revoked: bool,
    pub(super) sha256: Option<&'a str>,
    pub(super) other: Vec<&'a str>,
}

impl<'a> DetailMeta<'a> {
    pub(super) fn parse(detail: Option<&'a str>) -> Self {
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
        Glyph::Preview
    } else {
        Glyph::Puzzle
    }
}

fn troubled(status: Status) -> bool {
    matches!(status, Status::Unverified | Status::Incompatible)
}

/// A fact with its name. The names share one column, so that values line up.
/// A second language goes below the first.
pub(super) fn fact(name: &str, value: impl IntoElement, t: ThemeTokens) -> Div {
    let (name, second) = name
        .split_once(" / ")
        .map_or((name, None), |(name, second)| (name, Some(second)));
    hstack(12.)
        .w_full()
        .flex_none()
        .items_start()
        .text_size(t.text_sm)
        .line_height(px((f32::from(t.text_sm) * 1.5).round()))
        .child(
            div()
                .flex_none()
                .w(px((92. * t.ui_scale.max(1.)).round()))
                .text_color(t.text_dim)
                .child(name.to_owned())
                .when_some(second, |v, second| {
                    v.child(
                        div()
                            .text_size(t.text_xs)
                            .text_color(t.text_faint)
                            .child(second.to_owned()),
                    )
                }),
        )
        .child(div().flex_1().min_w_0().child(value))
}

/// A digest, for the value of a fact.
pub(super) fn digest(value: &str, t: ThemeTokens) -> Div {
    div()
        .font_family(t.font_mono)
        .text_size(t.text_xs)
        .text_color(t.text_dim)
        .child(value.to_owned())
}

/// The text to read before agreeing to anything. It scrolls on its own above
/// the buttons, and assistive tools get all of it as one label.
pub(super) fn reading(
    id: &'static str,
    label: impl Into<SharedString>,
    scroll: &ScrollHandle,
    t: ThemeTokens,
) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Group)
        .aria_label(label)
        .w_full()
        .flex_shrink_1()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(scroll)
        .p(px(16.))
        .flex()
        .flex_col()
        .gap(t.sp_3)
        .text_size(t.text_sm)
        .line_height(relative(1.5))
}

fn command(
    page: &Rc<Page>,
    action: Action,
    id: impl Into<SharedString>,
    name: impl Into<SharedString>,
    cx: &Context<Desktop>,
) -> Stateful<Div> {
    let active = page.clone();
    command_button(
        id,
        name,
        page.handle(action),
        cx,
        move |view, window, cx| {
            view.plugin_action(&active, action, window, cx);
        },
    )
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
        .p(px(8.))
        .gap(px(2.))
        .overflow_y_scroll()
        .track_scroll(&page.list);
    for i in data.page() {
        let item = &data.items[i];
        let id = item.owner.id();
        let selected = i == data.selected;
        let meta = DetailMeta::parse(item.detail.as_deref());
        let mut state = item.status.label().to_owned();
        if let Some(version) = meta.version {
            state.push_str(" · v");
            state.push_str(version);
        }
        if meta.pinned {
            state.push_str(" · 已固定");
        }
        let row = command(
            page,
            Action::Select(i),
            format!("plugins-row-{id}"),
            format!("{}，{}", id, item.status.label()),
            cx,
        )
        .aria_selected(selected)
        .relative()
        .w_full()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(8.))
        .px(px(8.))
        .py(px(5.))
        .rounded(t.r_sm)
        .border_1()
        .border_color(rgba(0))
        .cursor_pointer()
        .text_color(if selected { t.text } else { t.text_muted })
        .when(selected, |el| el.bg(t.selected).child(active_accent_bar(t)))
        .when(!selected, |el| {
            el.hover(move |s| s.bg(t.hover).text_color(t.text))
        })
        .active(move |s| s.bg(t.selected))
        .focus_visible(move |s| s.border_color(t.accent))
        .child(icons::muted(item_kind_glyph(&item.tags), IconSize::Sm, t))
        .child(
            vstack(1.)
                .flex_1()
                .min_w_0()
                .child(ellipsis_text(id.to_owned()).text_size(t.text_sm))
                .child(ellipsis_text(state).text_size(t.text_xs).text_color(
                    if troubled(item.status) {
                        t.danger
                    } else {
                        t.text_faint
                    },
                )),
        );
        list = list.child(row);
    }
    let range = data.page();
    let turn = |action, id, name, label| {
        style_button(
            command(page, action, id, name, cx),
            ButtonStyle::new(ButtonVariant::Ghost, ButtonSize::Xs),
            t,
        )
        .child(label)
    };
    div()
        .w(relative(0.38))
        .flex_none()
        .min_w_0()
        .flex()
        .flex_col()
        .border_r_1()
        .border_color(t.line)
        .child(list)
        .when(data.items.len() > PAGE_SIZE, |column| {
            column.child(
                hbetween(6.)
                    .w_full()
                    .flex_none()
                    .p(px(8.))
                    .border_t_1()
                    .border_color(t.line)
                    .child(turn(
                        Action::Previous,
                        "plugins-previous",
                        "上一组插件",
                        "上一组",
                    ))
                    .child(
                        div()
                            .flex_none()
                            .font_family(t.font_mono)
                            .text_size(t.text_xs)
                            .text_color(t.text_faint)
                            .child(format!(
                                "{}-{} / {}",
                                range.start + 1,
                                range.end,
                                data.items.len()
                            )),
                    )
                    .child(turn(Action::Next, "plugins-next", "下一组插件", "下一组")),
            )
        })
}

fn details(page: &Rc<Page>, t: ThemeTokens, cx: &Context<Desktop>) -> Div {
    let Some(item) = page.snapshot.current() else {
        return div();
    };
    let id = item.owner.id();
    let meta = DetailMeta::parse(item.detail.as_deref());
    let mut state = vec![(item.status.label().into(), troubled(item.status))];
    state.extend(
        meta.version
            .map(|version| (format!("v{version}").into(), false)),
    );
    state.extend(meta.api.map(|api| (format!("API {api}").into(), false)));
    for (holds, label, problem) in [
        (meta.pinned, "已固定", false),
        (meta.suspended, "已停用", false),
        (meta.revoked, "此版本已撤销", true),
    ] {
        if holds {
            state.push((label.into(), problem));
        }
    }
    let about = item
        .tags
        .iter()
        .map(|tag| tag.label())
        .chain(meta.other.iter().copied())
        .collect::<Vec<_>>()
        .join(" · ");
    let button = |action, id: SharedString, name: String, variant, label| {
        style_button(
            command(page, action, id, name, cx),
            ButtonStyle::new(variant, ButtonSize::Sm),
            t,
        )
        .child(label)
    };

    let mut column = div()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .p(px(16.))
        .flex()
        .flex_col()
        .gap(t.sp_3)
        .child(
            hstack(12.)
                .w_full()
                .flex_none()
                .items_start()
                .child(
                    vstack(3.)
                        .flex_1()
                        .min_w_0()
                        .child(
                            ellipsis_text(id.to_owned())
                                .font_weight(FontWeight::MEDIUM)
                                .text_size(t.text_md),
                        )
                        .child(facts(state, t))
                        .when(!about.is_empty(), |v| {
                            v.child(
                                div()
                                    .text_size(t.text_xs)
                                    .text_color(t.text_faint)
                                    .child(about),
                            )
                        }),
                )
                .child(
                    hstack(6.)
                        .flex_none()
                        .when(item.configurable, |row| {
                            row.child(button(
                                Action::Preview,
                                "plugins-preview".into(),
                                format!("预览并启用本窗工作区 {id}"),
                                ButtonVariant::Primary,
                                "启用",
                            ))
                        })
                        .when(!page.snapshot.offers.is_empty(), |row| {
                            row.child(button(
                                Action::ReviewRun,
                                "plugins-review-run".into(),
                                format!("查看 {id} 的可用功能和授权"),
                                ButtonVariant::Primary,
                                "功能",
                            ))
                        })
                        .when(item.can_disable(), |row| {
                            row.child(button(
                                Action::Change(Change::Disable),
                                "plugins-disable".into(),
                                format!("在此资料的全部窗口停用 {id}"),
                                ButtonVariant::Secondary,
                                "停用",
                            ))
                        }),
                ),
        )
        .when_some(meta.sha256, |column, hash| {
            column.child(
                hstack(8.)
                    .w_full()
                    .flex_none()
                    .text_size(t.text_xs)
                    .text_color(t.text_faint)
                    .child(div().flex_none().child("SHA-256"))
                    .child(
                        ellipsis_text(hash.to_owned())
                            .flex_1()
                            .font_family(t.font_mono),
                    ),
            )
        });

    if item.permissions.is_empty() {
        let (label, tone) = if item.status == Status::Unverified {
            ("未核验发布者或安装包，无法启用。", BannerTone::Danger)
        } else if item.owner.registration().is_none() {
            ("目录没有权限提示。", BannerTone::Info)
        } else {
            ("未声明额外权限", BannerTone::Info)
        };
        column = column
            .child(kit::status_banner("plugins-no-permission", label, tone, t))
            .child(div().flex_1());
    } else {
        let granted = item
            .permissions
            .iter()
            .filter(|(_, grant)| grant.granted())
            .count();
        let count = item.permissions.len();
        column = column
            .child(kit::divider_h(t))
            .child(
                hbetween(8.)
                    .w_full()
                    .flex_none()
                    .child(kit::section_label("权限声明与授权", t))
                    .child(
                        div()
                            .flex_none()
                            .text_size(t.text_xs)
                            .text_color(t.text_faint)
                            .child(if granted > 0 {
                                format!("已授 {granted} / {count}")
                            } else {
                                format!("{count} 项")
                            }),
                    ),
            )
            .child(permissions(page, t, cx));
    }
    column.when(page.has(Action::ReviewPin), |column| {
        let manage = |action, id: &'static str, label: &'static str| {
            button(
                action,
                id.into(),
                format!("{} · {label}", item.owner.id()),
                ButtonVariant::Secondary,
                label,
            )
        };
        column.child(kit::divider_h(t)).child(
            hstack(6.)
                .w_full()
                .flex_none()
                .flex_wrap()
                .child(manage(Action::ReviewPin, "plugins-offline-pin", "版本固定"))
                .child(manage(
                    Action::ReviewUninstall,
                    "plugins-offline-remove",
                    "卸载",
                ))
                .child(manage(
                    Action::ReviewRevocation,
                    "plugins-offline-revoke",
                    "撤销信任",
                )),
        )
    })
}

/// Direct children of `#plugins-permissions` MUST stay 1-to-1 with
/// `item.permissions` so `page.permissions.scroll_to_item(position)` aligns.
fn permissions(page: &Rc<Page>, t: ThemeTokens, cx: &Context<Desktop>) -> Stateful<Div> {
    let mut rows = div()
        .id("plugins-permissions")
        .track_focus(page.handle(Action::Permissions))
        .role(Role::Group)
        .aria_label("权限声明与授权，按上下方向键逐行查看")
        .mx(px(-9.))
        .px(px(8.))
        .rounded(t.r_sm)
        .border_1()
        .border_color(rgba(0))
        .focus_visible(move |s| s.border_color(t.line_strong))
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(&page.permissions);
    let Some(item) = page.snapshot.current() else {
        return rows;
    };
    for (i, &(cap, grant)) in item.permissions.iter().enumerate() {
        let permission = permission_name(cap);
        let state = match grant {
            Grant::None => "未授权",
            Grant::User => "已授权",
            Grant::Delegated => "已委托",
            Grant::Hint => "目录提示",
        };
        let label = format!("{permission}，{state}");
        let row = hstack(8.)
            .id(("plugins-permission", i))
            .w_full()
            .flex_none()
            .min_h(t.row_h)
            .py(px(3.))
            .text_size(t.text_sm)
            .when(i > 0, |r| r.border_t_1().border_color(t.line))
            .child(
                hstack(6.)
                    .flex_1()
                    .min_w_0()
                    .child(ellipsis_text(permission).text_color(if grant.granted() {
                        t.text
                    } else {
                        t.text_muted
                    }))
                    .when_some(risk(cap), |r, (label, outbound)| {
                        r.child(
                            div()
                                .flex_none()
                                .text_size(t.text_xs)
                                .text_color(if outbound { t.danger } else { t.text_faint })
                                .child(label),
                        )
                    }),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(t.text_xs)
                    .text_color(if grant.granted() {
                        t.text
                    } else {
                        t.text_faint
                    })
                    .child(state),
            );
        rows = rows.child(if grant.granted() {
            row.child(
                style_button(
                    command(
                        page,
                        Action::Change(Change::Revoke(cap)),
                        format!("plugins-revoke-{i}"),
                        format!("{}，{label}，撤销此资料的全部相关授权", item.owner.id()),
                        cx,
                    ),
                    ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Xs),
                    t,
                )
                .child("撤销"),
            )
        } else {
            row.role(Role::Group).aria_label(label)
        });
    }
    rows
}

/// What a page is about, above the text to read.
fn heading(
    title: impl Into<SharedString>,
    about: Vec<(SharedString, bool)>,
    t: ThemeTokens,
) -> Div {
    vstack(3.)
        .w_full()
        .flex_none()
        .child(
            div()
                .font_weight(FontWeight::MEDIUM)
                .text_size(t.text_md)
                .child(title.into()),
        )
        .when(!about.is_empty(), |v| v.child(facts(about, t)))
}

/// One paragraph. Terms that hold for every plugin stay quiet.
fn paragraph(text: impl Into<SharedString>, quiet: bool, t: ThemeTokens) -> Div {
    div()
        .w_full()
        .flex_none()
        .text_color(if quiet { t.text_dim } else { t.text })
        .child(text.into())
}

fn review_panel(
    page: &Rc<Page>,
    review: &super::activation::Review,
    t: ThemeTokens,
    cx: &Context<Desktop>,
) -> (Stateful<Div>, Div) {
    let plan = &review.plan;
    let title = format!("只在此窗口启用 {}", plan.owner.id());
    let mut effects = vec![title.clone()];
    let identity = page
        .snapshot
        .current()
        .and_then(|item| item.detail.as_deref());
    effects.extend(identity.map(str::to_owned));
    let mut changes = Vec::new();
    if review.replacing {
        changes.push("会替换当前工作区。".to_owned());
    }
    if let Some(surface) = &plan.surface {
        let edge = if surface.left { "左" } else { "右" };
        let commands = surface
            .commands
            .iter()
            .map(|cmd| cmd.zh())
            .collect::<Vec<_>>()
            .join("、");
        changes.push(if commands.is_empty() {
            format!("在{edge}侧放置内容面板。")
        } else {
            format!("在{edge}侧显示{commands}。")
        });
        if surface.content {
            changes.push("内容面板不会自动启动查看器。".to_owned());
        }
    }
    if let Some(open) = plan.directory {
        changes.push(
            if open {
                "展开目录。"
            } else {
                "收起目录。"
            }
            .to_owned(),
        );
    }
    if plan.needs_theme {
        changes.push("允许更改本窗配色，授权一小时，关闭窗口时终止。".to_owned());
    } else if plan.colors.is_some() {
        changes.push("使用预设指定的内置主题。".to_owned());
    }
    if plan.skipped {
        changes.push("其余窗口、播放和来源设置保持原样。".to_owned());
    }
    let terms = "不运行插件代码。可用“恢复”退出。";
    effects.extend(changes.iter().cloned());
    effects.push(terms.to_owned());
    let confirm = if plan.needs_theme {
        "同意主题权限并启用"
    } else {
        "确认启用"
    };
    let meta = DetailMeta::parse(identity);
    let mut about = Vec::new();
    about.extend(
        meta.version
            .map(|version| (format!("v{version}").into(), false)),
    );
    about.extend(meta.api.map(|api| (format!("API {api}").into(), false)));

    let text = reading("plugins-effects", effects.join("\n"), &page.list, t)
        .child(heading(title, about, t))
        .child(
            vstack(2.)
                .w_full()
                .flex_none()
                .children(changes.into_iter().map(|line| paragraph(line, false, t))),
        )
        .child(paragraph(terms, true, t))
        .when_some(meta.sha256, |v, hash| {
            v.child(kit::divider_h(t))
                .child(fact("SHA-256", digest(hash, t), t))
        });
    let actions = kit::modal_footer(t).child(
        style_button(
            command(
                page,
                Action::Confirm(plan.needs_theme),
                "plugins-approve",
                format!("{confirm} {}", plan.owner.id()),
                cx,
            ),
            ButtonStyle::new(ButtonVariant::Primary, ButtonSize::Md),
            t,
        )
        .child(confirm),
    );
    (text, actions)
}

fn run_review(
    page: &Rc<Page>,
    review: &super::learning::Review,
    t: ThemeTokens,
    cx: &Context<Desktop>,
) -> (Stateful<Div>, Div) {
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

    let count = page.snapshot.offers.len();
    let mut about: Vec<(SharedString, bool)> = Vec::new();
    if count > 1 {
        about.push((format!("{} / {count}", review.index + 1).into(), false));
    }
    if let Some(item) = current_item {
        about.push((item.owner.id().to_owned().into(), false));
    }
    if !offer.command.is_empty() {
        about.push((offer.command.clone().into(), false));
    }
    let mut text = reading("plugins-run-effects", label, &page.list, t)
        .child(heading(purpose, about, t))
        .child(match review.blocked {
            Some(reason) => paragraph(reason, false, t).text_color(t.danger),
            None => paragraph(scope, false, t),
        })
        .child(kit::divider_h(t));

    let mut terms = vstack(6.).w_full().flex_none();
    for line in &consent_lines {
        if let Some((name, value)) = line.split_once(" · ") {
            terms = terms.child(fact(name, value.to_owned(), t));
        }
    }
    // The lines above already name a single permission.
    if review.blocked.is_none() && (offer.required.len() > 1 || consent_lines.is_empty()) {
        let names = offer
            .required
            .iter()
            .map(|&cap| (permission_name(cap).into(), consent::is_outbound(cap)))
            .collect();
        terms = terms.child(fact(
            "必要权限",
            facts(names, t).text_size(t.text_sm).text_color(t.text),
            t,
        ));
    }
    let meta = DetailMeta::parse(current_item.and_then(|item| item.detail.as_deref()));
    text = text.child(terms.when_some(meta.sha256, |v, hash| {
        v.child(fact("SHA-256", digest(hash, t), t))
    }));
    if review.blocked.is_none() {
        text = text
            .when(review.optional.contains(&Capability::ReadMediaAudio), |v| {
                v.child(paragraph(
                    "将读取播放状态。每次点击最多分析 15 秒本地音频，不上传。",
                    false,
                    t,
                ))
            })
            .child(paragraph(
                if offer.purpose == Purpose::Notifications {
                    "仅替换此窗口前一次功能授权。切换媒体或关窗时撤销。"
                } else {
                    "仅替换此窗口前一次功能授权。切换媒体或关窗时撤销；授权最长一小时，可在插件中心提前撤销。"
                },
                true,
                t,
            ));
    }

    let mut choices = hstack(6.).flex_wrap().mr_auto().when(count > 1, |row| {
        row.child(
            style_button(
                command(
                    page,
                    Action::NextRun,
                    "plugins-run-next",
                    "查看下一项功能",
                    cx,
                ),
                ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Md),
                t,
            )
            .child("下一项"),
        )
    });
    if review.blocked.is_none() {
        for (i, &cap) in offer
            .optional
            .iter()
            .enumerate()
            .filter(|(_, cap)| review.supports(**cap))
        {
            let checked = review.optional.contains(&cap);
            // Keep exact "+ {perm}" / "✓ {perm}" label required by UIA probes.
            let label = format!(
                "{} {}",
                if checked { "✓" } else { "+" },
                permission_name(cap)
            );
            choices = choices.child(
                style_button(
                    command(
                        page,
                        Action::Optional(cap),
                        format!("plugins-run-option-{i}"),
                        label.clone(),
                        cx,
                    ),
                    ButtonStyle::new(ButtonVariant::Chip, ButtonSize::Md).selected(checked),
                    t,
                )
                .aria_selected(checked)
                .child(label),
            );
        }
    }
    let approve = review.blocked.is_none().then(|| {
        let confirm = match offer.purpose {
            Purpose::Notifications => "同意并预览一次",
            Purpose::ScriptCommand => "同意并运行脚本",
            Purpose::ScriptPanel => "同意并挂载面板",
            _ => "同意并打开",
        };
        style_button(
            command(page, Action::ApproveRun, "plugins-run-approve", confirm, cx),
            ButtonStyle::new(ButtonVariant::Primary, ButtonSize::Md),
            t,
        )
        .child(confirm)
    });
    (text, kit::modal_footer(t).child(choices).children(approve))
}

/// Lay out a finished summary: what is about to happen, what it applies to,
/// then the terms right above the button that accepts them.
fn install_summary(summary: &str, t: ThemeTokens) -> Vec<Div> {
    let mut lines = summary
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let first = lines.next().unwrap_or_default();
    let mut head = first.split(" · ");
    let title = head.next().unwrap_or_default().to_owned();
    let mut rows = vstack(6.).w_full().flex_none();
    let mut terms = vstack(2.).w_full().flex_none();
    for line in lines {
        let named = line
            .split_once(" · ")
            .filter(|(name, _)| {
                matches!(
                    *name,
                    "来源"
                        | "社区来源"
                        | "已核来源"
                        | "公钥 SHA-256"
                        | "包 SHA-256"
                        | "声明权限"
                        | "新增权限"
                        | "移除权限"
                        | "声明变化"
                        | "可选依赖"
                )
            })
            .or_else(|| {
                ["宿主", "审批时间"].into_iter().find_map(|name| {
                    let value = line.strip_prefix(name)?.strip_prefix(' ')?;
                    Some((name, value))
                })
            });
        if let Some((name, value)) = named {
            rows = rows.child(if name.ends_with("SHA-256") {
                fact(name, digest(value, t), t)
            } else {
                fact(
                    name,
                    div()
                        .when(name == "新增权限", |v| v.text_color(t.danger))
                        .child(value.to_owned()),
                    t,
                )
            });
        } else {
            terms = terms.child(paragraph(line.to_owned(), false, t));
        }
    }
    vec![
        heading(
            title,
            head.map(|part| (part.to_owned().into(), false)).collect(),
            t,
        ),
        kit::divider_h(t),
        rows,
        kit::divider_h(t),
        terms,
    ]
}

/// Ways to add a plugin, then what the list below shows.
fn toolbar(page: &Rc<Page>, t: ThemeTokens, cx: &Context<Desktop>) -> Option<Div> {
    let data = &page.snapshot;
    let button = |action, id: &'static str, name: String, label: &'static str| {
        style_button(
            command(page, action, id, name, cx),
            ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Sm),
            t,
        )
        .child(label)
    };
    let mut add: Vec<Stateful<Div>> = Vec::new();
    #[cfg(feature = "devtools")]
    if page.has(Action::ReviewInstall) {
        add.push(button(
            Action::ReviewInstall,
            "plugins-install-review",
            "核验本测试资料的离线包和独立公钥".into(),
            "核验测试包",
        ));
        if page.has(Action::RevokeInstall) {
            add.push(button(
                Action::RevokeInstall,
                "plugins-install-revoke",
                format!(
                    "撤销 {} 当前测试版的信任，停止此资料全部窗口的相关调用",
                    data.current().map_or("", |item| item.owner.id())
                ),
                "撤销此版本信任",
            ));
        }
    }
    if page.has(Action::ReviewPackage) {
        add.push(button(
            Action::ReviewPackage,
            "plugins-offline-open",
            "选择离线插件包，核验独立签名审批后再确认安装或更新".into(),
            "安装离线包",
        ));
        add.push(button(
            Action::InspectBundled,
            "plugins-bundle-inspect",
            "核验随附包，查看来源和权限状态，不安装或运行插件".into(),
            "核验随附包",
        ));
    }
    if add.is_empty() && !data.can_filter() {
        return None;
    }
    let both = !add.is_empty() && data.can_filter();
    Some(
        hstack(6.)
            .w_full()
            .flex_none()
            .flex_wrap()
            .px(px(16.))
            .py(px(8.))
            .border_b_1()
            .border_color(t.line)
            .children(add)
            .when(both, |bar| bar.child(kit::dock_sep(t)))
            .when(data.can_filter(), |bar| {
                let chip = |action, id: &'static str, label: String, verb, set| {
                    style_button(
                        command(page, action, id, format!("{label}，{verb}"), cx),
                        ButtonStyle::new(ButtonVariant::Chip, ButtonSize::Sm).selected(set),
                        t,
                    )
                    .child(label)
                };
                bar.child(chip(
                    Action::Tag,
                    "plugins-tag",
                    format!("标签 · {}", data.filters.tag.label()),
                    "切换标签",
                    data.filters.tag != Tag::All,
                ))
                .child(chip(
                    Action::Status,
                    "plugins-status",
                    format!("状态 · {}", data.filters.status.label()),
                    "切换状态",
                    data.filters.status != Status::All,
                ))
                .child(
                    div()
                        .flex_none()
                        .ml_auto()
                        .text_size(t.text_xs)
                        .text_color(t.text_faint)
                        .child(format!("{} 项", data.items.len())),
                )
            }),
    )
}

/// The line below the list, if there is anything to say about it.
fn remark(page: &Page) -> Option<(&'static str, &'static str, BannerTone)> {
    let data = &page.snapshot;
    if let Some(outcome) = page.message {
        return Some(match outcome {
            Ok(done) => ("plugins-message", done, BannerTone::Accent),
            Err(problem) => ("plugins-message", problem, BannerTone::Danger),
        });
    }
    if data.examples {
        return Some((
            "plugins-example-note",
            "仅本窗口的内嵌示例，不读取安装记录。",
            BannerTone::Info,
        ));
    }
    if data.directory.is_some() {
        return Some((
            "plugins-discovery",
            "目录仅供查找，权限提示不代表安装包声明或已授权。",
            BannerTone::Info,
        ));
    }
    let item = data.current()?;
    Some(if item.status == Status::Unverified {
        (
            "plugins-unverified",
            "仅显示本机安装记录，没有运行插件。",
            BannerTone::Info,
        )
    } else {
        (
            "plugins-scope",
            "撤销和停用影响这份资料的所有窗口和调用方，不会卸载插件。",
            BannerTone::Info,
        )
    })
}

impl Desktop {
    pub(in crate::ui) fn plugins_overlay(
        &self,
        panel: &Panel,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        // Security invariant: Plugin Center and all consent/install prompts
        // strictly use host `self.appearance` (never plugin workspace overrides).
        let t = self.appearance.tokens();
        let scale = t.ui_scale.max(1.);
        let page = &panel.page;
        let data = &page.snapshot;
        let live = self
            .plugin_owner()
            .read(cx)
            .current(profile(self.mode), data);
        let bundled = live && matches!(page.readout, Some(Readout::Bundled(_)));
        let running = match &page.readout {
            Some(Readout::Notification(_, running)) if live => Some(*running),
            _ => None,
        };
        let title = if live && let Some(confirmation) = &panel.install {
            confirmation.title
        } else if bundled {
            "随附包核验"
        } else if running.is_some() {
            self.waiting_panel_title().unwrap_or("插件通知预览")
        } else if live && page.run.is_some() {
            "本窗功能和权限"
        } else if live && page.review.is_some() {
            "确认工作区影响"
        } else if data.examples {
            "隔离示例"
        } else if live && data.directory.is_some() {
            "本地目录"
        } else {
            "插件中心"
        };

        // One action does it all: from any page past the list it leads back,
        // and on the list it reads the records again.
        let parent = if bundled || running == Some(false) {
            Some("返回插件列表")
        } else if live && page.reviewing() && running.is_none() {
            Some("取消并返回插件列表")
        } else if live && data.directory.is_some() && running.is_none() {
            Some("返回安装列表")
        } else {
            None
        };
        let idle = panel.loading.is_none();
        let refresh = |name| command(page, Action::Refresh, "plugins-refresh", name, cx);
        let back = parent
            .filter(|_| idle)
            .map(|name| kit::style_back_button(refresh(name), t).into_any_element());
        let mut actions = hstack(2.).flex_none();
        let text = ButtonStyle::new(ButtonVariant::Ghost, ButtonSize::Md);
        if live && idle && data.allows_local() && !page.reviewing() {
            if !data.examples {
                actions = actions.child(
                    style_button(
                        command(
                            page,
                            Action::Browse,
                            "plugins-browse",
                            "选择本地插件目录 JSON 文件",
                            cx,
                        ),
                        text,
                        t,
                    )
                    .child(if data.directory.is_some() {
                        "重新选择"
                    } else {
                        "本地目录"
                    }),
                );
            }
            #[cfg(feature = "devtools")]
            {
                let label = if data.examples {
                    "退出示例"
                } else {
                    "隔离示例"
                };
                actions = actions.child(
                    style_button(
                        command(page, Action::Examples, "plugins-examples", label, cx),
                        text,
                        t,
                    )
                    .child(label),
                );
            }
        }
        if idle && parent.is_none() {
            actions = actions.child(if running == Some(true) {
                style_button(refresh("取消执行并返回插件列表"), text, t).child("取消")
            } else if live {
                kit::style_icon_button(
                    refresh("刷新插件状态"),
                    Glyph::Refresh,
                    false,
                    false,
                    false,
                    t,
                )
            } else {
                style_button(refresh("刷新插件状态"), text, t).child("刷新")
            });
        }
        let actions = actions.child(kit::style_icon_button(
            command(page, Action::Close, "plugins-close", "关闭插件中心", cx),
            Glyph::Close,
            false,
            false,
            false,
            t,
        ));

        let dialog = kit::modal_card(
            &page.handles[0].1,
            title,
            (640. * scale).round(),
            (560. * scale).round(),
            false,
            t,
        )
        .font_family(t.font_ui)
        .text_size(t.text_md)
        .text_color(t.text)
        .child(kit::modal_header(
            back,
            title,
            None,
            Some(actions.into_any_element()),
            t,
        ));
        let notice = |id, text, tone| {
            div()
                .w_full()
                .flex_none()
                .px(px(16.))
                .py(px(20.))
                .child(kit::status_banner(id, text, tone, t))
        };

        let dialog = if let Some(loading) = &panel.loading {
            dialog.child(notice("plugins-loading", loading.label, BannerTone::Info))
        } else if !live {
            dialog.child(notice(
                "plugins-stale",
                "插件或权限已变化。请刷新后再操作。",
                BannerTone::Danger,
            ))
        } else if let Some(review) = &page.review {
            let (text, actions) = review_panel(page, review, t, cx);
            dialog.child(text).child(actions)
        } else if let Some(run) = &page.run {
            let (text, actions) = run_review(page, run, t, cx);
            dialog.child(text).child(actions)
        } else if let Some(Readout::Bundled(details)) = &page.readout {
            dialog.child(offline::bundled::report(page, details, t))
        } else if let Some(Readout::Notification(text, _)) = &page.readout {
            dialog.child(
                reading("plugins-notification", text.clone(), &page.list, t)
                    .accessibility_id("plugins-notification")
                    .role(Role::Status)
                    .child(paragraph(text.clone(), false, t)),
            )
        } else if page.reviewing() {
            dialog.when_some(panel.install.as_ref(), |dialog, confirmation| {
                let variant = if confirmation.destructive {
                    ButtonVariant::Danger
                } else {
                    ButtonVariant::Primary
                };
                dialog
                    .child(
                        reading(
                            "plugins-install-summary",
                            confirmation.summary.clone(),
                            &page.list,
                            t,
                        )
                        .children(install_summary(&confirmation.summary, t)),
                    )
                    .child(
                        kit::modal_footer(t).child(
                            style_button(
                                command(
                                    page,
                                    Action::ApproveInstall,
                                    "plugins-install-confirm",
                                    format!("{}，{}", confirmation.title, confirmation.confirm),
                                    cx,
                                ),
                                ButtonStyle::new(variant, ButtonSize::Md),
                                t,
                            )
                            .child(confirmation.confirm),
                        ),
                    )
            })
        } else {
            let dialog = dialog.children(toolbar(page, t, cx));
            let dialog = if let Some(empty) = data.empty_message() {
                dialog.child(
                    div()
                        .id("plugins-empty")
                        .accessibility_id("plugins-empty")
                        .role(Role::Status)
                        .aria_label(empty)
                        .w_full()
                        .flex_none()
                        .px(px(24.))
                        .py(px(48.))
                        .text_center()
                        .text_color(t.text_dim)
                        .child(empty),
                )
            } else {
                // A fixed height keeps the window still while the selection moves.
                dialog.child(
                    div()
                        .w_full()
                        .h(px((320. * scale).round()))
                        .flex_shrink_1()
                        .min_h_0()
                        .flex()
                        .child(listing(page, t, cx))
                        .child(details(page, t, cx)),
                )
            };
            dialog.when_some(remark(page), |dialog, (id, text, tone)| {
                dialog.child(kit::modal_footer(t).child(kit::status_banner(id, text, tone, t)))
            })
        };

        kit::modal_backdrop("plugins-backdrop", px(0.), t)
            .on_pinch(|_, _, cx| cx.stop_propagation())
            .child(dialog)
    }
}
