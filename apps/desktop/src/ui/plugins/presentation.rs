//! Every control uses the player's command button and a handle owned by one
//! page. Permission labels are host copy, never text supplied by a plugin.
//! Host-controlled plugin management and consent dialogs always render with
//! host `self.appearance` tokens (never a plugin workspace theme override).
use super::{
    Action, Change, Desktop, Grant, PAGE_SIZE, Page, Panel, Readout, Status,
    catalog::{Purpose, Tag},
    command_button, consent, offline, profile,
};
use crate::ui::kit::{
    self, BannerTone, ButtonSize, ButtonStyle, ButtonVariant, Glyph, IconSize, ThemeTokens,
    ellipsis_text, facts, hbetween, hstack, icons, style_button, vstack,
};
use gpui::{
    Context, Div, FontWeight, Role, ScrollHandle, SharedString, Stateful, div, prelude::*, px,
    relative, rgba,
};
use iris_plugin_host::Capability;
use std::rc::Rc;

macro_rules! capabilities {
    ($(($bit:literal, $var:ident, $id:literal, $zh:literal, $en:literal)),* $(,)?) => {
        fn capability_meta(capability: Capability) -> (u32, &'static str, &'static str, &'static str) {
            match capability {
                $(Capability::$var => (1u32 << $bit, $id, $zh, $en),)*
            }
        }

        pub(in crate::ui) fn parse_capability_id(id: &str) -> Option<Capability> {
            match id {
                $($id => Some(Capability::$var),)*
                _ => None,
            }
        }
    };
}

capabilities! {
    (0, ReadState, "read_state", "读取播放状态", "Read playback state"),
    (1, ControlPlayback, "control_playback", "控制播放和窗口", "Control playback and window"),
    (2, MediaSource, "media_source", "提供媒体来源", "Provide media sources"),
    (3, UrlResolver, "url_resolver", "解析媒体链接", "Resolve media URLs"),
    (4, MediaEnhance, "media_enhance", "补充媒体信息", "Enhance media metadata"),
    (5, Annotations, "annotations", "管理标注", "Manage annotations"),
    (6, Secrets, "secrets", "使用凭据存储", "Use credential storage"),
    (7, Notifications, "notifications", "发送通知", "Send notifications"),
    (8, UiSidebar, "ui_sidebar", "显示侧栏", "Show sidebar panel"),
    (9, UiDockPanel, "ui_dock_panel", "显示停靠面板", "Show dock panel"),
    (10, UiTextChanges, "ui_text_changes", "接收文本变更", "Receive text changes"),
    (11, InsertVideoFrame, "insert_video_frame", "插入视频帧", "Insert video frames"),
    (12, ReadSubtitleCue, "read_subtitle_cue", "读取字幕片段", "Read subtitle cues"),
    (13, TranscribeAudio, "transcribe_audio", "转写音频", "Transcribe audio"),
    (14, ReadMediaAudio, "read_media_audio", "读取媒体音频片段", "Read media audio clips"),
    (15, ReadSelectedResource, "read_selected_resource", "按需读取本次选中的资源片段", "Read selected resource slices"),
    (16, ReadLocalFiles, "read_local_files", "读取指定本地文件", "Read selected local files"),
    (17, UiStatus, "ui_status", "显示状态项", "Show status items"),
    (18, UiOverlay, "ui_overlay", "叠加画面", "Draw video overlay"),
    (19, UiToolbar, "ui_toolbar", "显示工具栏按钮", "Show toolbar buttons"),
    (20, UiModal, "ui_modal", "显示对话框", "Show modal dialogs"),
    (21, UiTheme, "ui_theme", "更改主题", "Change theme"),
    (22, NetHttp, "net_http", "发送 HTTP 请求", "Send HTTP requests"),
    (23, UploadSelection, "upload_selection", "上传所选内容", "Upload selected content"),
    (24, NetWs, "net_ws", "连接 WebSocket", "Open WebSocket connections"),
    (25, NetTcp, "net_tcp", "建立 TCP 连接", "Open TCP connections"),
    (26, ReadChapters, "read_chapters", "读取章节", "Read chapters"),
    (27, SubtitleTranslate, "subtitle_translate", "发送字幕进行翻译", "Send subtitles for translation"),
}

#[inline]
pub(super) fn capability_bit(capability: Capability) -> u32 {
    capability_meta(capability).0
}

pub(in crate::ui) fn capability_id(capability: Capability) -> &'static str {
    capability_meta(capability).1
}

pub(in crate::ui) fn permission_label(capability: Capability, english: bool) -> &'static str {
    let (_, _, zh, en) = capability_meta(capability);
    if english { en } else { zh }
}

pub(super) fn permission_name(capability: Capability) -> &'static str {
    permission_label(capability, false)
}

pub(super) fn is_sensitive_capability(capability: Capability) -> bool {
    use Capability::*;
    matches!(
        capability,
        UiTheme
            | MediaSource
            | Secrets
            | ReadMediaAudio
            | ReadLocalFiles
            | ReadSelectedResource
            | ControlPlayback
    )
}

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

#[derive(Default)]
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
        let mut meta = Self::default();
        for s in detail.unwrap_or_default().split(" · ").map(str::trim) {
            if s.is_empty() {
                continue;
            }
            if let Some(v) = s.strip_prefix("版本 ") {
                meta.version = Some(v);
            } else if let Some(a) = s.strip_prefix("接口 ") {
                meta.api = Some(a);
            } else if s == "已固定" {
                meta.pinned = true;
            } else if s == "已停用" {
                meta.suspended = true;
            } else if s == "此版本已撤销" {
                meta.revoked = true;
            } else if let Some(h) = s.strip_prefix("SHA-256 ") {
                meta.sha256 = Some(h);
            } else {
                meta.other.push(s);
            }
        }
        meta
    }

    fn version_api_facts(&self) -> Vec<(SharedString, bool)> {
        let mut out = Vec::new();
        if let Some(v) = self.version {
            out.push((format!("v{v}").into(), false));
        }
        if let Some(api) = self.api {
            out.push((format!("API {api}").into(), false));
        }
        out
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

pub(super) fn fact(name: &str, value: impl IntoElement, t: ThemeTokens) -> Div {
    let (name, second) = name
        .split_once(" / ")
        .map_or((name, None), |(n, s)| (n, Some(s)));
    let key_col = div()
        .flex_none()
        .w(px((92. * t.ui_scale.max(1.)).round()))
        .text_color(t.text_dim)
        .child(name.to_owned())
        .when_some(second, |v, s| {
            v.child(
                div()
                    .text_size(t.text_xs)
                    .text_color(t.text_faint)
                    .child(s.to_owned()),
            )
        });
    hstack(12.)
        .w_full()
        .flex_none()
        .items_start()
        .text_size(t.text_sm)
        .line_height(px((f32::from(t.text_sm) * 1.5).round()))
        .child(key_col)
        .child(div().flex_1().min_w_0().child(value))
}

pub(super) fn digest(value: &str, t: ThemeTokens) -> Div {
    div()
        .font_family(t.font_mono)
        .text_size(t.text_xs)
        .text_color(t.text_dim)
        .child(value.to_owned())
}

pub(super) fn reading(
    id: &'static str,
    label: impl Into<SharedString>,
    scroll: &ScrollHandle,
    t: ThemeTokens,
) -> Stateful<Div> {
    vstack(12.)
        .id(id)
        .role(Role::Group)
        .aria_label(label)
        .w_full()
        .flex_shrink_1()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(scroll)
        .p(px(16.))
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

pub(super) fn cmd_btn(
    page: &Rc<Page>,
    action: Action,
    id: impl Into<SharedString>,
    (name, label): (impl Into<SharedString>, impl Into<SharedString>),
    style: ButtonStyle,
    t: ThemeTokens,
    cx: &Context<Desktop>,
) -> Stateful<Div> {
    style_button(command(page, action, id, name, cx), style, t).child(label.into())
}

fn listing(page: &Rc<Page>, t: ThemeTokens, cx: &Context<Desktop>) -> Div {
    let data = &page.snapshot;
    let mut list = vstack(2.)
        .id("plugins-list")
        .flex_1()
        .min_h_0()
        .p(px(8.))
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
        let state_color = if troubled(item.status) {
            t.danger
        } else {
            t.text_faint
        };
        let labels = vstack(1.)
            .flex_1()
            .min_w_0()
            .child(ellipsis_text(id.to_owned()).text_size(t.text_sm))
            .child(
                ellipsis_text(state)
                    .text_size(t.text_xs)
                    .text_color(state_color),
            );
        let row = command(
            page,
            Action::Select(i),
            format!("plugins-row-{id}"),
            format!("{id}，{}", item.status.label()),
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
        .when(selected, |el| el.bg(t.selected))
        .when(!selected, |el| {
            el.hover(move |s| s.bg(t.hover).text_color(t.text))
        })
        .active(move |s| s.bg(t.selected))
        .focus_visible(move |s| s.border_color(t.accent))
        .child(icons::muted(item_kind_glyph(&item.tags), IconSize::Sm, t))
        .child(labels);
        list = list.child(row);
    }
    let mut col = vstack(0.)
        .w(relative(0.38))
        .flex_none()
        .min_w_0()
        .border_r_1()
        .border_color(t.line)
        .child(list);
    if data.items.len() > PAGE_SIZE {
        let range = data.page();
        let xs = ButtonStyle::new(ButtonVariant::Ghost, ButtonSize::Xs);
        let turn = |a, id, n, l| cmd_btn(page, a, id, (n, l), xs, t, cx);
        let count_el = div()
            .flex_none()
            .font_family(t.font_mono)
            .text_size(t.text_xs)
            .text_color(t.text_faint)
            .child(format!(
                "{}-{} / {}",
                range.start + 1,
                range.end,
                data.items.len()
            ));
        col = col.child(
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
                .child(count_el)
                .child(turn(Action::Next, "plugins-next", "下一组插件", "下一组")),
        );
    }
    col
}

fn details(page: &Rc<Page>, t: ThemeTokens, cx: &Context<Desktop>) -> Div {
    let Some(item) = page.snapshot.current() else {
        return div();
    };
    let id = item.owner.id();
    let meta = DetailMeta::parse(item.detail.as_deref());
    let mut state = vec![(item.status.label().into(), troubled(item.status))];
    state.extend(meta.version_api_facts());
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
    let btn = |action, id_str: &'static str, name: String, variant, label| {
        let style = ButtonStyle::new(variant, ButtonSize::Sm);
        cmd_btn(page, action, id_str, (name, label), style, t, cx)
    };

    let title_col = vstack(3.)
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
        });
    let mut act_row = hstack(6.).flex_none();
    for (on, act, bid, name, var, lbl) in [
        (
            item.configurable,
            Action::Preview,
            "plugins-preview",
            format!("预览并启用本窗工作区 {id}"),
            ButtonVariant::Primary,
            "启用",
        ),
        (
            !page.snapshot.offers.is_empty(),
            Action::ReviewRun,
            "plugins-review-run",
            format!("查看 {id} 的可用功能和授权"),
            ButtonVariant::Primary,
            "功能",
        ),
        (
            item.can_disable(),
            Action::Change(Change::Disable),
            "plugins-disable",
            format!("在此资料的全部窗口停用 {id}"),
            ButtonVariant::Secondary,
            "停用",
        ),
    ] {
        if on {
            act_row = act_row.child(btn(act, bid, name, var, lbl));
        }
    }

    let mut column = vstack(12.)
        .flex_1()
        .min_w_0()
        .min_h_0()
        .p(px(16.))
        .child(
            hstack(12.)
                .w_full()
                .flex_none()
                .items_start()
                .child(title_col)
                .child(act_row),
        )
        .when_some(meta.sha256, |col, hash| {
            col.child(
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
        let granted = item.permissions.iter().filter(|(_, g)| g.granted()).count();
        let count = item.permissions.len();
        let summary = if granted > 0 {
            format!("已授 {granted} / {count}")
        } else {
            format!("{count} 项")
        };
        let count_lbl = div()
            .flex_none()
            .text_size(t.text_xs)
            .text_color(t.text_faint)
            .child(summary);
        column = column
            .child(kit::divider_h(t))
            .child(
                hbetween(8.)
                    .w_full()
                    .flex_none()
                    .child(kit::section_label("权限声明与授权", t))
                    .child(count_lbl),
            )
            .child(permissions(page, t, cx));
    }
    if page.has(Action::ReviewPin) {
        let mut manage_row = hstack(6.).w_full().flex_none().flex_wrap();
        for (a, bid, lbl) in [
            (Action::ReviewPin, "plugins-offline-pin", "版本固定"),
            (
                Action::ReviewRollback,
                "plugins-offline-rollback",
                "核对回退",
            ),
            (Action::ReviewUninstall, "plugins-offline-remove", "卸载"),
            (
                Action::ReviewRevocation,
                "plugins-offline-revoke",
                "撤销信任",
            ),
        ] {
            manage_row = manage_row.child(btn(
                a,
                bid,
                format!("{id} · {lbl}"),
                ButtonVariant::Secondary,
                lbl,
            ));
        }
        column = column.child(kit::divider_h(t)).child(manage_row);
    }
    column
}

/// Direct children of `#plugins-permissions` MUST stay 1-to-1 with `item.permissions`.
fn permissions(page: &Rc<Page>, t: ThemeTokens, cx: &Context<Desktop>) -> Stateful<Div> {
    let mut rows = vstack(0.)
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
        let active = grant.granted();
        let left = hstack(6.)
            .flex_1()
            .min_w_0()
            .child(ellipsis_text(permission).text_color(if active { t.text } else { t.text_muted }))
            .when_some(permission_risk(cap, false), |r, (tag, out)| {
                r.child(
                    div()
                        .flex_none()
                        .text_size(t.text_xs)
                        .text_color(if out { t.danger } else { t.text_faint })
                        .child(tag),
                )
            });
        let row = hstack(8.)
            .id(("plugins-permission", i))
            .w_full()
            .flex_none()
            .min_h(t.row_h)
            .py(px(3.))
            .text_size(t.text_sm)
            .when(i > 0, |r| r.border_t_1().border_color(t.line))
            .child(left)
            .child(
                div()
                    .flex_none()
                    .text_size(t.text_xs)
                    .text_color(if active { t.text } else { t.text_faint })
                    .child(state),
            );
        rows = rows.child(if active {
            row.child(cmd_btn(
                page,
                Action::Change(Change::Revoke(cap)),
                format!("plugins-revoke-{i}"),
                (
                    format!("{}，{label}，撤销此资料的全部相关授权", item.owner.id()),
                    "撤销",
                ),
                ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Xs),
                t,
                cx,
            ))
        } else {
            row.role(Role::Group).aria_label(label)
        });
    }
    rows
}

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
    let identity = page
        .snapshot
        .current()
        .and_then(|item| item.detail.as_deref());
    let mut effects = vec![title.clone()];
    effects.extend(identity.map(str::to_owned));
    let mut changes = Vec::new();
    if review.replacing {
        changes.push("会替换当前工作区。".to_owned());
    }
    if let Some(surface) = &plan.surface {
        if let Some(page) = &surface.player_page {
            changes.push(format!(
                "仅预览播放页（{page}）的原生控件。不会启用其他页面、导航、来源浏览或附加工具。"
            ));
        }
        let edge = if surface.left { "左" } else { "右" };
        let cmds: Vec<_> = surface.commands.iter().map(|c| c.zh()).collect();
        changes.push(if cmds.is_empty() {
            format!("在{edge}侧放置内容面板。")
        } else {
            format!("在{edge}侧显示{}。", cmds.join("、"))
        });
        if surface.content {
            changes.push("内容面板不会自动启动查看器。".to_owned());
        }
        if surface.position.is_some() || surface.duration.is_some() {
            changes.push("播放时间由本窗口直接显示。".to_owned());
        }
    }
    if let Some(open) = plan.directory {
        changes.push(
            (if open {
                "展开目录。"
            } else {
                "收起目录。"
            })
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
    let text = reading("plugins-effects", effects.join("\n"), &page.list, t)
        .child(heading(title, meta.version_api_facts(), t))
        .child(
            vstack(2.)
                .w_full()
                .flex_none()
                .children(changes.into_iter().map(|l| paragraph(l, false, t))),
        )
        .child(paragraph(terms, true, t))
        .when_some(meta.sha256, |v, hash| {
            v.child(kit::divider_h(t))
                .child(fact("SHA-256", digest(hash, t), t))
        });
    let actions = kit::modal_footer(t).child(cmd_btn(
        page,
        Action::Confirm(plan.needs_theme),
        "plugins-approve",
        (format!("{confirm} {}", plan.owner.id()), confirm),
        ButtonStyle::new(ButtonVariant::Primary, ButtonSize::Md),
        t,
        cx,
    ));
    (text, actions)
}

fn purpose_copy(
    purpose: Purpose,
) -> (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
) {
    match purpose {
        Purpose::Overlay => (
            "画面叠层 · Overlay",
            "在当前视频或图片上绘制静态图形和文字。插件不读取画面、文件或路径，不联网，不保存设置。可在插件中心撤销叠层权限，或恢复默认外观清除叠层。\nDraw a static layer on this video or image. No media access, network or saved settings. Revoke the permission or reset appearance to clear it.",
            "本窗当前视频或图片的画面",
            "Current video or image in this window",
            "同意并运行叠层命令",
        ),
        Purpose::Notifications => (
            "通知预览",
            "仅在本窗运行一次已安装的命令，最多 10 秒。只显示插件原有通知，不提供媒体内容，不保存结果或更改画面。",
            "当前窗口单次通知预览",
            "Single notification preview in this window",
            "同意并预览一次",
        ),
        Purpose::Compare => (
            "挑片 · Compare photos",
            "在本机运行一次比较命令，最多 10 秒。插件不接收照片或路径。仅比较所选目录内的照片。评分与筛选复制需另授标注权限，复制前确认目标。\nRun the command once, up to 10 seconds. No photos or paths are sent to the plugin. Ratings and filtered copies require annotations permission. Confirm the destination before copying.",
            "当前已选本地照片目录",
            "Selected local photo folder",
            "同意并打开",
        ),
        Purpose::Highlights => (
            "高能片段 · Highlights",
            "运行一次插件命令以请求面板，最多 10 秒。命令不含影音或路径。无热度数据时保留普通进度条。\nRun the plugin command once to request a panel, up to 10 seconds. The command carries no media or paths.",
            "当前资料库影音的高能片段",
            "Highlights for current library media",
            "同意并打开",
        ),
        Purpose::Study => (
            "媒体笔记 · Media notes",
            "运行一次插件命令以请求面板，最多 10 秒。命令不含笔记或影音。插入前请核对目标。\nRun the plugin command once to request a panel, up to 10 seconds. The command carries no notes or media. Review the destination before inserting.",
            "当前资料库影音的学习笔记",
            "Study notes for current library media",
            "同意并打开",
        ),
        Purpose::Minutes => (
            "本地影音纪要",
            "在本机确认向选定的笔记追加纪要，不会将笔记传给插件。",
            "当前资料库影音的选定通用笔记",
            "Selected general note for current media",
            "同意并打开",
        ),
        Purpose::ScriptCommand => (
            "脚本命令 · Script command",
            "仅在本窗沙箱中运行一次已签名核验的脚本命令。所有控件与权限由宿主统一门控，禁用、撤权或关窗立即失效。",
            "当前窗口单次已核验脚本命令",
            "Single verified script command in this window",
            "同意并运行脚本",
        ),
        Purpose::ScriptPanel => (
            "脚本面板 · Script panel",
            "在本窗挂载已签名核验的脚本面板，复用统一语义控件与读屏门控。仅授予本窗当前媒体代次权限，切媒、撤权或关窗立即销毁。",
            "当前窗口已核验脚本面板",
            "Verified script panel in this window",
            "同意并挂载面板",
        ),
    }
}

fn run_review(
    page: &Rc<Page>,
    review: &super::learning::Review,
    t: ThemeTokens,
    cx: &Context<Desktop>,
) -> (Stateful<Div>, Div) {
    let offer = &review.offer;
    let (title, scope, target_zh, target_en, confirm) = purpose_copy(offer.purpose);
    let count = page.snapshot.offers.len();
    let mut effects = vec![format!("{}/{count} · {title}", review.index + 1)];
    let current_item = page.snapshot.current();
    if let Some(item) = current_item {
        effects.push(item.owner.id().to_owned());
        if let Some(id) = &item.detail {
            effects.push(id.to_string());
        }
    }
    if !offer.command.is_empty() {
        effects.push(format!("声明标识 · {}", offer.command));
        effects.push(format!("插件命令 · {}", offer.title));
    }
    let mut consent_lines: Vec<String> = Vec::new();
    if let Some(item) = current_item
        && let Some(&first_cap) = offer.required.first()
    {
        let access = iris_plugin_host::grants::Access::local(
            first_cap,
            iris_plugin_host::grants::Requester::User,
            1,
            1,
        );
        let req =
            consent::ConsentRequest::local_user(item.owner.id(), access, target_zh, target_en);
        if let Ok(dialog) = consent::ConsentDialog::present(&req) {
            consent_lines.extend(dialog.lines().iter().cloned());
            effects.extend(dialog.lines().iter().cloned());
        }
    }
    let audio_note = "将读取播放状态。每次点击最多分析 15 秒本地音频，不上传。";
    if let Some(reason) = review.blocked {
        effects.push(reason.to_owned());
    } else {
        effects.push(scope.to_owned());
        effects.push("仅替换此窗口前一次功能授权。切换媒体或关窗时撤销。".to_owned());
        if offer.purpose != Purpose::Notifications {
            effects.push("授权最长一小时，可在插件中心提前撤销。".to_owned());
        }
        let names: Vec<_> = offer.required.iter().map(|&c| permission_name(c)).collect();
        effects.push(format!("必要权限 · {}", names.join("、")));
        if review.optional.contains(&Capability::ReadMediaAudio) {
            effects.push(audio_note.to_owned());
        }
    }

    let mut about: Vec<(SharedString, bool)> = Vec::new();
    if count > 1 {
        about.push((format!("{} / {count}", review.index + 1).into(), false));
    }
    if let Some(item) = current_item {
        about.push((item.owner.id().to_owned().into(), false));
    }
    if !offer.command.is_empty() {
        about.push((format!("{} · {}", offer.title, offer.command).into(), false));
    }
    let mut text = reading("plugins-run-effects", effects.join("\n"), &page.list, t)
        .child(heading(title, about, t))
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
        let expiry_note = if offer.purpose == Purpose::Notifications {
            "仅替换此窗口前一次功能授权。切换媒体或关窗时撤销。"
        } else {
            "仅替换此窗口前一次功能授权。切换媒体或关窗时撤销；授权最长一小时，可在插件中心提前撤销。"
        };
        text = text
            .when(review.optional.contains(&Capability::ReadMediaAudio), |v| {
                v.child(paragraph(audio_note, false, t))
            })
            .child(paragraph(expiry_note, true, t));
    }

    let mut choices = hstack(6.).flex_wrap().mr_auto().when(count > 1, |row| {
        row.child(cmd_btn(
            page,
            Action::NextRun,
            "plugins-run-next",
            ("查看下一项功能", "下一项"),
            ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Md),
            t,
            cx,
        ))
    });
    if review.blocked.is_none() {
        for (i, &cap) in offer
            .optional
            .iter()
            .enumerate()
            .filter(|(_, c)| review.supports(**c))
        {
            let checked = review.optional.contains(&cap);
            let label = format!(
                "{} {}",
                if checked { "✓" } else { "+" },
                permission_name(cap)
            );
            let style = ButtonStyle::new(ButtonVariant::Chip, ButtonSize::Md).selected(checked);
            choices = choices.child(
                cmd_btn(
                    page,
                    Action::Optional(cap),
                    format!("plugins-run-option-{i}"),
                    (label.clone(), label),
                    style,
                    t,
                    cx,
                )
                .aria_selected(checked),
            );
        }
    }
    let approve = review.blocked.is_none().then(|| {
        cmd_btn(
            page,
            Action::ApproveRun,
            "plugins-run-approve",
            (confirm, confirm),
            ButtonStyle::new(ButtonVariant::Primary, ButtonSize::Md),
            t,
            cx,
        )
    });
    (text, kit::modal_footer(t).child(choices).children(approve))
}

fn install_summary(summary: &str, t: ThemeTokens) -> Vec<Div> {
    let mut lines = summary.lines().map(str::trim).filter(|l| !l.is_empty());
    let mut head = lines.next().unwrap_or_default().split(" · ");
    let title = head.next().unwrap_or_default().to_owned();
    let (mut rows, mut terms) = (
        vstack(6.).w_full().flex_none(),
        vstack(2.).w_full().flex_none(),
    );
    const NAMED: &[&str] = &[
        "来源",
        "社区来源",
        "官方来源",
        "已核来源",
        "公钥 SHA-256",
        "包 SHA-256",
        "声明权限",
        "新增权限",
        "移除权限",
        "声明变化",
        "可选依赖",
    ];
    for line in lines {
        let named = line
            .split_once(" · ")
            .filter(|(n, _)| NAMED.contains(n))
            .or_else(|| {
                ["宿主", "审批时间"]
                    .into_iter()
                    .find_map(|n| Some((n, line.strip_prefix(n)?.strip_prefix(' ')?)))
            });
        if let Some((name, value)) = named {
            let val = if name.ends_with("SHA-256") {
                digest(value, t)
            } else {
                div()
                    .when(name == "新增权限", |v| v.text_color(t.danger))
                    .child(value.to_owned())
            };
            rows = rows.child(fact(name, val, t));
        } else {
            terms = terms.child(paragraph(line.to_owned(), false, t));
        }
    }
    let about = head.map(|p| (p.to_owned().into(), false)).collect();
    vec![
        heading(title, about, t),
        kit::divider_h(t),
        rows,
        kit::divider_h(t),
        terms,
    ]
}

fn toolbar(page: &Rc<Page>, t: ThemeTokens, cx: &Context<Desktop>) -> Option<Div> {
    let data = &page.snapshot;
    let sec = ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Sm);
    let button = |a, id: &'static str, name: String, lbl: &'static str| {
        cmd_btn(page, a, id, (name, lbl), sec, t, cx)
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
            let cur = data.current().map_or("", |it| it.owner.id());
            add.push(button(
                Action::RevokeInstall,
                "plugins-install-revoke",
                format!("撤销 {cur} 当前测试版的信任，停止此资料全部窗口的相关调用"),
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
    let has_add = !add.is_empty();
    let mut bar = hstack(6.)
        .w_full()
        .flex_none()
        .flex_wrap()
        .px(px(16.))
        .py(px(8.))
        .border_b_1()
        .border_color(t.line)
        .children(add);
    if data.can_filter() {
        if has_add {
            bar = bar.child(kit::dock_sep(t));
        }
        let chip = |action, id: &'static str, label: String, verb, set| {
            let style = ButtonStyle::new(ButtonVariant::Chip, ButtonSize::Sm).selected(set);
            cmd_btn(
                page,
                action,
                id,
                (format!("{label}，{verb}"), label),
                style,
                t,
                cx,
            )
        };
        bar = bar
            .child(chip(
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
            );
    }
    Some(bar)
}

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
    Some(if data.current()?.status == Status::Unverified {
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
            Some(Readout::Notification(_, r)) if live => Some(*r),
            _ => None,
        };
        let title = if live && let Some(c) = &panel.install {
            c.title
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
        let ghost = ButtonStyle::new(ButtonVariant::Ghost, ButtonSize::Md);
        if live && idle && data.allows_local() && !page.reviewing() {
            if !data.examples {
                let lbl = if data.directory.is_some() {
                    "重新选择"
                } else {
                    "本地目录"
                };
                let pair = ("选择本地插件目录 JSON 文件", lbl);
                actions = actions.child(cmd_btn(
                    page,
                    Action::Browse,
                    "plugins-browse",
                    pair,
                    ghost,
                    t,
                    cx,
                ));
            }
            #[cfg(feature = "devtools")]
            {
                let lbl = if data.examples {
                    "退出示例"
                } else {
                    "隔离示例"
                };
                actions = actions.child(cmd_btn(
                    page,
                    Action::Examples,
                    "plugins-examples",
                    (lbl, lbl),
                    ghost,
                    t,
                    cx,
                ));
            }
        }
        if idle && parent.is_none() {
            actions = actions.child(if running == Some(true) {
                style_button(refresh("取消执行并返回插件列表"), ghost, t).child("取消")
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
                style_button(refresh("刷新插件状态"), ghost, t).child("刷新")
            });
        }
        let close_raw = command(page, Action::Close, "plugins-close", "关闭插件中心", cx);
        let close_btn = kit::style_icon_button(close_raw, Glyph::Close, false, false, false, t);
        let right_el = Some(actions.child(close_btn).into_any_element());
        let header = kit::modal_header(back, title, None, right_el, t);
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
        .child(header);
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
            dialog.child(offline::bundled::report(page, details, t, cx))
        } else if let Some(Readout::Notification(text, _)) = &page.readout {
            dialog.child(
                reading("plugins-notification", text.clone(), &page.list, t)
                    .accessibility_id("plugins-notification")
                    .role(Role::Status)
                    .child(paragraph(text.clone(), false, t)),
            )
        } else if page.reviewing() {
            if let Some(c) = panel.install.as_ref() {
                let variant = if c.destructive {
                    ButtonVariant::Danger
                } else {
                    ButtonVariant::Primary
                };
                let confirm_btn = cmd_btn(
                    page,
                    Action::ApproveInstall,
                    "plugins-install-confirm",
                    (format!("{}，{}", c.title, c.confirm), c.confirm),
                    ButtonStyle::new(variant, ButtonSize::Md),
                    t,
                    cx,
                );
                dialog
                    .child(
                        reading("plugins-install-summary", c.summary.clone(), &page.list, t)
                            .children(install_summary(&c.summary, t)),
                    )
                    .child(kit::modal_footer(t).child(confirm_btn))
            } else {
                dialog
            }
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
            dialog.when_some(remark(page), |d, (id, text, tone)| {
                d.child(kit::modal_footer(t).child(kit::status_banner(id, text, tone, t)))
            })
        };

        kit::modal_backdrop("plugins-backdrop", px(0.), t)
            .on_pinch(|_, _, cx| cx.stop_propagation())
            .child(dialog)
    }
}
