//! Every control uses the player's command button and a handle owned by one
//! page. Permission labels are host copy, never text supplied by a plugin.
use super::{
    ACCENT, Action, Change, Desktop, Grant, HOVER, LINE, PAGE_SIZE, Page, Panel, Readout,
    SECONDARY, Status, TEXT, command_button, offline, profile,
};
use gpui::{Context, Div, Role, Stateful, Window, div, prelude::*, px, relative, rgb, rgba};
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
        .detail
        .as_deref()
        .into_iter()
        .chain(item.tags.iter().map(|tag| tag.label()))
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
        .when(item.configurable, |head| {
            head.child(
                button(
                    page,
                    Action::Preview,
                    "plugins-preview",
                    format!("预览并启用本窗工作区 {}", item.owner.id()),
                    cx,
                )
                .child("启用…"),
            )
        })
        .when(!page.snapshot.offers.is_empty(), |head| {
            head.child(
                button(
                    page,
                    Action::ReviewRun,
                    "plugins-review-run",
                    format!("查看 {} 的可用功能和授权", item.owner.id()),
                    cx,
                )
                .child("功能…"),
            )
        })
        .when(item.can_disable(), |head| {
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
        let label = if item.status == Status::Unverified {
            "未核验发布者或安装包，无法启用。"
        } else if item.owner.registration().is_none() {
            "目录没有权限提示。"
        } else {
            "未声明额外权限"
        };
        return details.child(status("plugins-no-permission", label));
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
            Grant::Hint => "目录提示",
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
        rows = rows.child(if !grant.granted() {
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

fn review_panel(
    page: &Rc<Page>,
    review: &super::activation::Review,
    height: f32,
    cx: &Context<Desktop>,
) -> Div {
    let plan = &review.plan;
    let mut effects = vec![format!("只在此窗口启用 {}", plan.owner.id())];
    if let Some(identity) = page
        .snapshot
        .current()
        .and_then(|item| item.detail.as_ref())
    {
        effects.push(identity.clone());
    }
    if review.replacing {
        effects.push("会替换当前工作区。".to_owned());
    }
    if let Some(surface) = &plan.surface {
        let edge = if surface.left { "左" } else { "右" };
        let commands = surface
            .commands
            .iter()
            .map(|cmd| cmd.zh())
            .collect::<Vec<_>>()
            .join("、");
        effects.push(if commands.is_empty() {
            format!("在{edge}侧放置内容面板。")
        } else {
            format!("在{edge}侧显示{commands}。")
        });
        if surface.content {
            effects.push("内容面板不会自动启动查看器。".to_owned());
        }
    }
    if let Some(open) = plan.directory {
        effects.push(
            if open {
                "展开目录。"
            } else {
                "收起目录。"
            }
            .to_owned(),
        );
    }
    if plan.needs_theme {
        effects.push("允许更改本窗配色，授权一小时，关闭窗口时终止。".to_owned());
    } else if plan.colors.is_some() {
        effects.push("使用预设指定的内置主题。".to_owned());
    }
    if plan.skipped {
        effects.push("其余窗口、播放和来源设置保持原样。".to_owned());
    }
    effects.push("不运行插件代码。可用“恢复”退出。".to_owned());
    let label = effects.join("\n");
    let confirm = if plan.needs_theme {
        "同意主题权限并启用"
    } else {
        "确认启用"
    };
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(
            div()
                .id("plugins-effects")
                .role(Role::Group)
                .aria_label(label.clone())
                .max_h(px(height + 20.))
                .overflow_y_scroll()
                .track_scroll(&page.list)
                .child(label),
        )
        .child(
            button(
                page,
                Action::Confirm(plan.needs_theme),
                "plugins-approve",
                format!("{confirm} {}", plan.owner.id()),
                cx,
            )
            .text_color(rgb(ACCENT))
            .child(confirm),
        )
}

fn run_review(
    page: &Rc<Page>,
    review: &super::learning::Review,
    height: f32,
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
    if let Some(item) = page.snapshot.current() {
        effects.push(item.owner.id().to_owned());
        if let Some(id) = &item.detail {
            effects.push(id.clone());
        }
    }
    if !offer.command.is_empty() {
        effects.push(format!("声明标识 · {}", offer.command));
    }
    if let Some(item) = page.snapshot.current()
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
    let mut actions = div().flex().flex_wrap().gap(px(6.));
    if page.snapshot.offers.len() > 1 {
        actions = actions.child(
            button(
                page,
                Action::NextRun,
                "plugins-run-next",
                "查看下一项功能",
                cx,
            )
            .child("下一项"),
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
            let label = format!(
                "{} {}",
                if checked { "✓" } else { "+" },
                permission_name(cap)
            );
            actions = actions.child(
                button(
                    page,
                    Action::Optional(cap),
                    format!("plugins-run-option-{i}"),
                    label.clone(),
                    cx,
                )
                .aria_selected(checked)
                .child(label),
            );
        }
        let confirm = match offer.purpose {
            Purpose::Notifications => "同意并预览一次",
            Purpose::ScriptCommand => "同意并运行脚本",
            Purpose::ScriptPanel => "同意并挂载面板",
            _ => "同意并打开",
        };
        actions = actions.child(
            button(page, Action::ApproveRun, "plugins-run-approve", confirm, cx)
                .text_color(rgb(ACCENT))
                .child(confirm),
        );
    }
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(
            div()
                .id("plugins-run-effects")
                .role(Role::Group)
                .aria_label(label.clone())
                .max_h(px(height))
                .overflow_y_scroll()
                .track_scroll(&page.list)
                .child(label),
        )
        .child(actions)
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
            .plugin_owner()
            .read(cx)
            .current(profile(self.mode), data);
        let size = window.viewport_size();
        let width = (f32::from(size.width) - 20.).clamp(280., 680.);
        let height = (f32::from(size.height) - 174.).clamp(86., 248.);
        let height = if page.has(Action::ReviewPackage) {
            let controls = if width < 318. && data.current().is_some() {
                111.
            } else if width < 520. && data.current().is_some() {
                75.
            } else {
                39.
            };
            (height - controls).max(60.)
        } else {
            height
        };
        #[cfg(feature = "devtools")]
        let height = if page.has(Action::ReviewInstall) {
            (height - 39.).max(60.)
        } else {
            height
        };
        let browse = if data.directory.is_some() {
            "重新选择"
        } else {
            "本地目录"
        };
        let notification = matches!(page.readout, Some(Readout::Notification(..)));
        let title = if live && matches!(page.readout, Some(Readout::Bundled(_))) {
            "随附包核验"
        } else if live && notification {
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
        let title = if live && let Some(confirmation) = &panel.install {
            confirmation.title
        } else {
            title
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
        let header = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(div().flex_1().text_size(px(16.)).child(title))
            .when(
                live && data.allows_local()
                    && !data.examples
                    && !page.reviewing()
                    && panel.loading.is_none(),
                |header| {
                    header.child(
                        button(
                            page,
                            Action::Browse,
                            "plugins-browse",
                            "选择本地插件目录 JSON 文件",
                            cx,
                        )
                        .child(browse),
                    )
                },
            );
        #[cfg(feature = "devtools")]
        let header = header.when(
            live && data.allows_local() && !page.reviewing() && panel.loading.is_none(),
            |header| {
                let label = if data.examples {
                    "退出示例"
                } else {
                    "隔离示例"
                };
                header.child(
                    button(page, Action::Examples, "plugins-examples", label, cx).child(label),
                )
            },
        );
        let header = header
            .when(panel.loading.is_none(), |header| {
                header.child(
                    button(page, Action::Refresh, "plugins-refresh", refresh_name, cx)
                        .child(refresh),
                )
            })
            .child(button(page, Action::Close, "plugins-close", "关闭插件中心", cx).child("关闭"));
        let mut dialog = div()
            .id(&page.handles[0].1)
            .role(Role::Dialog)
            .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
            .aria_label(title)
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
        if let Some(loading) = &panel.loading {
            dialog = dialog.child(status("plugins-loading", loading.label));
        } else if !live {
            dialog = dialog.child(status(
                "plugins-stale",
                "插件或权限已变化。请刷新后再操作。",
            ));
        } else if let Some(review) = &page.review {
            dialog = dialog.child(review_panel(page, review, height, cx));
        } else if let Some(run) = &page.run {
            dialog = dialog.child(run_review(page, run, height, cx));
        } else if let Some(Readout::Bundled(details)) = &page.readout {
            dialog = dialog.child(offline::bundled::report(page, details, height));
        } else if let Some(Readout::Notification(text, _)) = &page.readout {
            dialog = dialog.child(
                status("plugins-notification", text.clone())
                    .max_h(px(height))
                    .overflow_y_scroll()
                    .track_scroll(&page.list),
            );
        } else if page.reviewing() {
            if let Some(confirmation) = &panel.install {
                let summary = confirmation.summary.clone();
                dialog = dialog
                    .child(
                        div()
                            .id("plugins-install-summary")
                            .role(Role::Group)
                            .aria_label(summary.clone())
                            .max_h(px(height))
                            .overflow_y_scroll()
                            .track_scroll(&page.list)
                            .child(summary),
                    )
                    .child(
                        button(
                            page,
                            Action::ApproveInstall,
                            "plugins-install-confirm",
                            format!("{}，{}", confirmation.title, confirmation.confirm),
                            cx,
                        )
                        .text_color(rgb(ACCENT))
                        .child(confirmation.confirm),
                    );
            }
        } else {
            if page.has(Action::ReviewPackage) {
                let mut row = div().flex().flex_wrap().gap(px(6.)).child(
                    button(
                        page,
                        Action::ReviewPackage,
                        "plugins-offline-open",
                        "选择离线插件包，核验独立签名审批后再确认安装或更新",
                        cx,
                    )
                    .child("安装离线包…"),
                );
                row = row.child(
                    button(
                        page,
                        Action::InspectBundled,
                        "plugins-bundle-inspect",
                        "核验随附包，查看来源和权限状态，不安装或运行插件",
                        cx,
                    )
                    .child("核验随附包"),
                );
                if let Some(item) = data.current() {
                    for (action, id, label) in [
                        (Action::ReviewPin, "plugins-offline-pin", "版本固定…"),
                        (Action::ReviewUninstall, "plugins-offline-remove", "卸载…"),
                        (
                            Action::ReviewRevocation,
                            "plugins-offline-revoke",
                            "撤销信任…",
                        ),
                    ] {
                        row = row.child(
                            button(
                                page,
                                action,
                                id,
                                format!("{} · {label}", item.owner.id()),
                                cx,
                            )
                            .child(label),
                        );
                    }
                }
                dialog = dialog.child(row);
            }
            #[cfg(feature = "devtools")]
            if page.has(Action::ReviewInstall) {
                dialog = dialog.child(
                    div()
                        .flex()
                        .gap(px(6.))
                        .child(
                            button(
                                page,
                                Action::ReviewInstall,
                                "plugins-install-review",
                                "核验本测试资料的离线包和独立公钥",
                                cx,
                            )
                            .child("核验测试包…"),
                        )
                        .when(page.has(Action::RevokeInstall), |row| {
                            row.child(
                                button(
                                    page,
                                    Action::RevokeInstall,
                                    "plugins-install-revoke",
                                    format!(
                                        "撤销 {} 当前测试版的信任，停止此资料全部窗口的相关调用",
                                        data.current().map_or("", |item| item.owner.id())
                                    ),
                                    cx,
                                )
                                .child("撤销此版本信任"),
                            )
                        }),
                );
            }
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
            } else if data.examples {
                dialog = dialog.child(status(
                    "plugins-example-note",
                    "仅本窗口的内嵌示例，不读取安装记录。",
                ));
            } else if data.directory.is_some() {
                dialog = dialog.child(status(
                    "plugins-discovery",
                    "目录仅供查找，权限提示不代表安装包声明或已授权。",
                ));
            } else if data
                .current()
                .is_some_and(|item| item.status == Status::Unverified)
            {
                dialog = dialog.child(status(
                    "plugins-unverified",
                    "仅显示本机安装记录，没有运行插件。",
                ));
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
