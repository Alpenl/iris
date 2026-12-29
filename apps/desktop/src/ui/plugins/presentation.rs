//! Every control uses the player's command button and a handle owned by one
//! page. Permission labels are host copy, never text supplied by a plugin.
use super::{
    ACCENT, Action, Change, Desktop, Grant, HOVER, LINE, PAGE_SIZE, Page, Panel, SECONDARY, Status,
    TEXT, command_button, profile,
};
use gpui::{Context, Div, Role, Stateful, Window, div, prelude::*, px, relative, rgb, rgba};
use iris_plugin_host::Capability;
use std::rc::Rc;

fn permission_name(capability: Capability) -> &'static str {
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

fn button(
    page: &Rc<Page>,
    action: Action,
    id: impl Into<gpui::SharedString>,
    name: impl Into<gpui::SharedString>,
    cx: &Context<Desktop>,
) -> Stateful<Div> {
    let focus = page.handle(action);
    let active = page.clone();
    command_button(id, name, focus, cx, move |view, window, cx| {
        view.plugin_action(&active, action, window, cx);
    })
    .flex()
    .flex_none()
    .items_center()
    .justify_center()
    .cursor_pointer()
    .px(px(8.))
    .h(px(29.))
    .border_1()
    .border_color(rgb(LINE))
    .hover(|s| s.bg(rgb(HOVER)))
    .focus_visible(|s| s.border_color(rgb(ACCENT)))
}

fn status(id: &'static str, message: impl Into<gpui::SharedString>) -> Stateful<Div> {
    let message = message.into();
    div()
        .id(id)
        .role(Role::Status)
        .aria_label(message.clone())
        .text_color(rgb(SECONDARY))
        .child(message)
}

fn listing(page: &Rc<Page>, cx: &Context<Desktop>) -> Div {
    let data = &page.snapshot;
    let mut list = div()
        .id("plugins-list")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(&page.list);
    for i in data.page() {
        let item = &data.items[i];
        let id = item.owner.id();
        let selected = i == data.selected;
        let label = format!("{}，{}", id, item.status.label());
        let row = button(
            page,
            Action::Select(i),
            format!("plugins-row-{id}"),
            label,
            cx,
        )
        .aria_selected(selected)
        .justify_start()
        .when(selected, |el| el.bg(rgb(HOVER)).text_color(rgb(ACCENT)))
        .child(div().min_w_0().truncate().child(id.to_owned()));
        list = list.child(row);
    }
    div()
        .w(relative(0.36))
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(5.))
        .child(list)
        .when(data.items.len() > PAGE_SIZE, |column| {
            column.child(
                div()
                    .flex()
                    .justify_between()
                    .child(
                        button(page, Action::Previous, "plugins-previous", "上一组插件", cx)
                            .child("上一组"),
                    )
                    .child(
                        button(page, Action::Next, "plugins-next", "下一组插件", cx)
                            .child("下一组"),
                    ),
            )
        })
}

fn details(page: &Rc<Page>, cx: &Context<Desktop>) -> Div {
    let Some(item) = page.snapshot.current() else {
        return div();
    };
    let mut details = div().flex().flex_col().gap(px(4.)).flex_1().min_w_0();
    let tags = item
        .tags
        .iter()
        .map(|tag| tag.label())
        .collect::<Vec<_>>()
        .join(" · ");
    let head = div()
        .flex()
        .items_center()
        .gap(px(6.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(item.owner.id().to_owned()),
        )
        .child(div().text_color(rgb(SECONDARY)).child(item.status.label()))
        .when(item.status != Status::Disabled, |head| {
            head.child(
                button(
                    page,
                    Action::Change(Change::Disable),
                    "plugins-disable",
                    format!("在此资料的全部窗口停用 {}", item.owner.id()),
                    cx,
                )
                .child("停用"),
            )
        });
    details = details.child(head);
    if !tags.is_empty() {
        details = details.child(div().truncate().text_color(rgb(SECONDARY)).child(tags));
    }
    if item.permissions.is_empty() {
        return details.child(status("plugins-no-permission", "未声明额外权限"));
    }
    let mut rows = div()
        .id("plugins-permissions")
        .track_focus(page.handle(Action::Permissions))
        .role(Role::Group)
        .aria_label("权限声明与授权，按上下方向键逐行查看")
        .border_1()
        .border_color(rgb(LINE))
        .focus_visible(|s| s.border_color(rgb(ACCENT)))
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(&page.permissions);
    for (i, &(cap, grant)) in item.permissions.iter().enumerate() {
        let permission = permission_name(cap);
        let state = match grant {
            Grant::None => "未授权",
            Grant::User => "已授权",
            Grant::Delegated => "已委托",
        };
        let label = format!("{permission}，{state}");
        let row = div()
            .id(("plugins-permission", i))
            .flex()
            .flex_none()
            .h(px(32.))
            .items_center()
            .gap(px(6.))
            .child(div().min_w_0().flex_1().truncate().child(permission))
            .child(div().text_color(rgb(SECONDARY)).child(state));
        rows = rows.child(if grant == Grant::None {
            row.role(Role::Group).aria_label(label)
        } else {
            row.child(
                button(
                    page,
                    Action::Change(Change::Revoke(cap)),
                    format!("plugins-revoke-{i}"),
                    format!("{}，{label}，撤销此资料的全部相关授权", item.owner.id()),
                    cx,
                )
                .child("撤销"),
            )
        });
    }
    details.child(rows)
}

impl Desktop {
    pub(in crate::ui) fn plugins_overlay(
        &self,
        panel: &Panel,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let page = &panel.page;
        let data = &page.snapshot;
        let live = self
            .plugin_center
            .read(cx)
            .current(profile(self.mode), data);
        let size = window.viewport_size();
        let width = (f32::from(size.width) - 20.).clamp(280., 680.);
        let height = (f32::from(size.height) - 174.).clamp(86., 248.);
        let header = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(div().flex_1().text_size(px(16.)).child("插件中心"))
            .child(
                button(page, Action::Refresh, "plugins-refresh", "刷新插件状态", cx).child("刷新"),
            )
            .child(button(page, Action::Close, "plugins-close", "关闭插件中心", cx).child("关闭"));
        let mut dialog = div()
            .id(&page.handles[0].1)
            .role(Role::Dialog)
            .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
            .aria_label("插件中心")
            .w(px(width))
            .flex()
            .flex_col()
            .gap(px(10.))
            .p(px(14.))
            .border_1()
            .border_color(rgb(LINE))
            .bg(rgb(0x191a1d))
            .text_color(rgb(TEXT))
            .child(header);
        if !live {
            dialog = dialog.child(status(
                "plugins-stale",
                "插件或权限已变化。请刷新后再操作。",
            ));
        } else {
            if data.can_filter() {
                let tag = format!("标签 · {}", data.filters.tag.label());
                let state = format!("状态 · {}", data.filters.status.label());
                dialog = dialog.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            button(
                                page,
                                Action::Tag,
                                "plugins-tag",
                                format!("{tag}，切换标签"),
                                cx,
                            )
                            .child(tag),
                        )
                        .child(
                            button(
                                page,
                                Action::Status,
                                "plugins-status",
                                format!("{state}，切换状态"),
                                cx,
                            )
                            .child(state),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(rgb(SECONDARY))
                                .child(format!("{} 项", data.items.len())),
                        ),
                );
            }
            if let Some(empty) = data.empty_message() {
                dialog = dialog.child(status("plugins-empty", empty));
            } else {
                dialog = dialog.child(
                    div()
                        .flex()
                        .gap(px(12.))
                        .h(px(height))
                        .child(listing(page, cx))
                        .child(details(page, cx)),
                );
            }
            if let Some(message) = page.message {
                dialog = dialog.child(status("plugins-message", message));
            } else if data.current().is_some() {
                dialog = dialog.child(status(
                    "plugins-scope",
                    "撤销和停用影响这份资料的所有窗口和调用方，不会卸载插件。",
                ));
            }
        }
        div()
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x00000070))
            .child(dialog)
    }
}
