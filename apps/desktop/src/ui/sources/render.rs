//! Render only the current page. Never start a network request from render.
use super::{Action, Desktop, PAGE, Panel, Target, archive, media};
use crate::ui::{ACCENT, HOVER, LINE, SECONDARY, TEXT, controls::command_button};
use gpui::{Context, Div, Role, div, prelude::*, px, relative, rgb, rgba};
use std::rc::Rc;

fn hint(text: impl Into<gpui::SharedString>) -> Div {
    let text: gpui::SharedString = text.into();
    div().text_color(rgb(SECONDARY)).child(text)
}

// Show the complete normalized address on permission prompts, including
// canonical host spelling and path. Never hide an origin behind truncation.
fn address(mut value: &str) -> Div {
    let mut lines = div().flex().flex_col().flex_none();
    while !value.is_empty() {
        let (line, tail) = value.split_at(value.floor_char_boundary(48));
        lines = lines.child(line.to_owned());
        value = tail;
    }
    lines
}

impl Panel {
    fn heading(&self) -> &'static str {
        if let Some(browser) = &self.archive {
            browser.heading()
        } else if self.playing.is_some() {
            "WebDAV 点播"
        } else if self.playlist.is_some() {
            "核对 HLS 分片"
        } else if self.reading.is_some() {
            "正在准备点播"
        } else if self.save.is_some() {
            "另存单个文件"
        } else if self.review.is_some() {
            "确认只读浏览"
        } else if self.selected.is_some() {
            "所选文件"
        } else {
            "浏览 WebDAV 来源"
        }
    }

    fn contents(&self) -> Div {
        if let Some(browser) = &self.archive {
            return browser.contents(address);
        }
        let body = div().flex().flex_col().flex_none().gap(px(6.));
        if self.playing.is_some() {
            return body.child("当前窗口持有所选媒体的临时点播授权。")
                .child(hint("断开会立即停播并清理临时文件。返回播放会保留授权，直至换片、关闭窗口或授权到期。"));
        }
        if let Some(review) = &self.review {
            return body
                .child(address(review.folder.url().as_str()))
                .child(hint(review.warning()))
                .child("允许在此目录及子目录中逐层列出名称、大小和版本。打开文件前会再次确认。")
                .child(hint("仅限本窗口，30 分钟后到期。关闭浏览或断开会撤销授权。点播期间可在来源中手动断开。"));
        }
        let Some(session) = &self.session else {
            return body
                .child("WebDAV 目录地址")
                .child(self.field.clone())
                .child(hint("仅支持匿名访问。请勿输入账号、密码或带密钥的链接。"))
                .child(hint(
                    "公网使用 HTTPS。内网请填写 IP 地址和端口。检查地址时不会连接。也可单独选择本地 ZIP / CBZ。",
                ));
        };
        if let Some(item) = self.selected.and_then(|index| session.rows().get(index))
            && let Target::File {
                url,
                size: Some(size),
                ..
            } = &item.target
        {
            let body = body.child(address(url.as_str()));
            if let Some(playlist) = &self.playlist {
                let mut body = body
                    .child(playlist.summary())
                    .child(address(session.folder().url().as_str()))
                    .child(hint("确认后逐段读取并核对 SHA-256，最多将 16 MiB 媒体写入本次会话的私有临时目录后播放。在来源中停止并断开、换片、退出或授权到期后清理。"));
                for (index, (name, bytes)) in playlist.entries().enumerate() {
                    body = body
                        .child(hint(format!("第 {} 段 · {bytes} 字节", index + 1)))
                        .child(address(name));
                }
                return body;
            }
            if self.reading.is_some() {
                if let Some(progress) = self.media_progress {
                    let status = progress.description();
                    return body.child(
                        div()
                            .id("source-playback-status")
                            .role(Role::Status)
                            .aria_label(status.clone())
                            .text_color(rgb(SECONDARY))
                            .child(status),
                    );
                }
                if self.manifest_selected() {
                    return body.child(hint(
                        "正在按本次授权读取 HLS 内容。取消将中止当前请求并清理临时文件。",
                    ));
                }
                return body.child(hint(format!(
                    "正按范围读取 {size} 字节到本次会话的私有临时目录。取消会清理本次读取。"
                )));
            }
            if let Some(save) = &self.save {
                let status = save.description(*size);
                return body
                    .when_some(save.target(), |body, path| {
                        body.child(hint(if save.second_target().is_some() { "保存目标 1" } else { "保存目标" })).child(address(path))
                    })
                    .when_some(save.second_target(), |body, path| {
                        body.child(hint("保存目标 2")).child(address(path))
                    })
                    .child(
                        div()
                            .id("source-save-status")
                            .role(Role::Status)
                            .aria_label(status.clone())
                            .child(status),
                    )
                    .child(hint(if save.second_target().is_some() {
                        "可写的持久普通资料可在所有未完成项暂停后保留允许续传的断点。关闭或断开会清理未保留的临时文件，已保存的文件不受影响。"
                    } else {
                        "仅可写的持久普通资料支持跨重启保留断点。取消、关闭或断开会清理本次未保留的临时文件。"
                    }));
            }
            let playback = if self.manifest_selected() {
                if self
                    .selected
                    .is_some_and(|index| media::offered(session, index))
                {
                    "首次仅读取清单，确认分片后才读取媒体。仅支持本地直连的 HLS 点播。清单最多 64 KiB，声明时长最多 30 分钟。最多 32 个同目录、按 SHA-256 命名的 TS 分片（H.264 或 AAC），每段最多 8 MiB，合计最多 16 MiB。不支持直播、加密或外部地址。"
                } else {
                    "HLS 仅支持已确认的本地直连目录和 64 KiB 以内的非空清单，文件须有明确版本。"
                }
            } else if *size <= media::MAX_BYTES {
                "点播会先按范围读取整个文件，写入本次会话的私有临时目录。仅支持 32 MiB 内的标准 16 位 PCM WAV 和自含 MP4（H.264、HEVC 或 AAC）。在“浏览 WebDAV 来源”中停止并断开，或换片、退出、授权到期后清理。"
            } else {
                "文件超过 32 MiB，无法临时点播。"
            };
            return body
                .child(format!("所选版本共 {size} 字节。"))
                .child(hint(playback))
                .child(hint(
                    "以 PDF 打开会读取整份文件并交给离线组件。另存需要单独选择位置并确认。",
                ));
        }
        let body = body.child(
            div()
                .truncate()
                .child(session.folder().url().as_str().to_owned()),
        );
        if self.loading.is_some() {
            body.child(hint("正在读取目录，可随时断开。"))
        } else if session.rows().is_empty() {
            body.child(hint("此目录没有可浏览的项目。"))
        } else {
            let len = session.rows().len();
            body.child(hint(format!(
                "第 {}–{} 项，共 {len} 项 · 选择目录进入，选择文件查看读取范围",
                self.offset + 1,
                (self.offset + PAGE).min(len)
            )))
        }
    }

    fn label(&self, action: Action) -> String {
        match action {
            Action::Archive(command) => return command.label(self.archive.as_ref()),
            Action::Check => "检查地址",
            Action::Approve => "同意只读浏览",
            Action::Back => "返回",
            Action::Open => "允许并以 PDF 打开",
            Action::Viewers => "核对查看器（不读取内容）",
            Action::Play if self.manifest_selected() => "仅读取 HLS 清单",
            Action::Play => "允许临时读取并播放",
            Action::ApprovePlaylist => "允许读取列出的分片并播放",
            Action::CancelPlay => "取消点播",
            Action::Stop => "停止点播并断开",
            Action::SaveAs => "另存为…",
            Action::Pair(command) => return command.label(),
            Action::ConfirmSave => "确认下载",
            Action::PauseSave => "暂停",
            Action::ResumeSave => "继续下载",
            Action::KeepSave => "保留断点并断开",
            Action::RestoreSave => "确认恢复下载",
            Action::ReviewDiscard => "核对要丢弃的断点…",
            Action::DiscardSave => "确认丢弃此断点",
            Action::CancelSave => self
                .save
                .as_ref()
                .map_or("取消另存", |save| save.cancel_label()),
            Action::Up => "上级目录",
            Action::Refresh => "刷新",
            Action::Previous => "上一页",
            Action::Next => "下一页",
            Action::Disconnect => "断开",
            Action::Close if self.playing.is_some() => "返回播放",
            Action::Close => "关闭",
            Action::Row(index) => {
                let Some(item) = self.session.as_ref().and_then(|s| s.rows().get(index)) else {
                    return String::new();
                };
                return match &item.target {
                    Target::Folder(_) => format!("目录　{}", item.name),
                    Target::File {
                        size: Some(size),
                        etag: Some(_),
                        ..
                    } => format!("文件　{}　·　{size} 字节", item.name),
                    Target::File { .. } => format!("文件　{}　·　仅浏览", item.name),
                };
            }
        }
        .to_owned()
    }
}

impl Desktop {
    pub(in crate::ui) fn sources_overlay(
        &self,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        if self.document.is_some() || self.viewer_picker.is_some() {
            return None;
        }
        let panel = self.sources.as_ref()?;
        let mut body = div()
            .id(&panel.controls.first()?.1)
            .role(Role::Dialog)
            .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
            .aria_label(panel.heading())
            .w(px(580.))
            .max_w(relative(0.96))
            .max_h(relative(0.92))
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .p(px(16.))
            .gap(px(8.))
            .border_1()
            .border_color(rgb(LINE))
            .bg(rgb(0x191a1d))
            .text_color(rgb(TEXT))
            .child(div().text_size(px(16.)).child(panel.heading()))
            .child(panel.contents());
        let mut footer = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .justify_end()
            .gap(px(6.));
        for (slot, (action, focus)) in panel.controls.iter().enumerate() {
            let action = *action;
            let label = panel.label(action);
            let controls = panel.controls.clone();
            let row = matches!(
                action,
                Action::Row(_) | Action::Archive(archive::Action::Row(_))
            );
            let primary = matches!(
                action,
                Action::Open
                    | Action::Archive(archive::Action::Approve | archive::Action::Preview)
                    | Action::Play
                    | Action::ApprovePlaylist
                    | Action::Approve
                    | Action::Check
                    | Action::ConfirmSave
                    | Action::Pair(
                        super::save::PairAction::Confirm | super::save::PairAction::Restore
                    )
                    | Action::ResumeSave
                    | Action::RestoreSave
            );
            let button = command_button(
                format!("source-action-{slot}"),
                label.clone(),
                focus,
                cx,
                move |host, window, cx| {
                    if host
                        .sources
                        .as_ref()
                        .is_some_and(|active| Rc::ptr_eq(&active.controls, &controls))
                    {
                        host.source_action(action, window, cx);
                    }
                },
            )
            .flex()
            .flex_none()
            .items_center()
            .cursor_pointer()
            .px(px(10.))
            .h(px(30.))
            .border_1()
            .border_color(rgb(LINE))
            .when(primary, |v| v.text_color(rgb(ACCENT)))
            .hover(|v| v.bg(rgb(HOVER)))
            .focus_visible(|v| v.border_color(rgb(ACCENT)))
            .child(div().min_w_0().truncate().child(label));
            if row {
                body = body.child(button);
            } else {
                footer = footer.child(button);
            }
        }
        if let Some(message) = panel.notice {
            body = body.child(
                div()
                    .id("source-notice")
                    .role(Role::Status)
                    .aria_label(message)
                    .text_color(rgb(ACCENT))
                    .child(message),
            );
        }
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgba(0x00000070))
                .child(body.child(footer)),
        )
    }
}
