//! Render only the current page. Never start a network request from render.
use super::{Action, Desktop, PAGE, Panel, Target, archive, media};
use crate::ui::{ACCENT, HOVER, LINE, SECONDARY, TEXT, controls::command_button, kit::Appearance};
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
    fn heading(&self, a: Appearance) -> &'static str {
        if let Some(browser) = &self.archive {
            browser.heading(a.english())
        } else if self.playing.is_some() {
            a.label("WebDAV 点播", "WebDAV playback")
        } else if self.direct_cancel.is_some() {
            a.label("正在准备直链点播", "Preparing direct URL playback")
        } else if self.direct_review.is_some() {
            a.label("确认直链点播", "Confirm direct URL playback")
        } else if self.playlist.is_some() {
            a.label("核对 HLS 分片", "Review HLS segments")
        } else if self.reading.is_some() {
            a.label("正在准备点播", "Preparing playback")
        } else if self.save.is_some() {
            a.label("另存单个文件", "Save single file")
        } else if self.review.is_some() {
            a.label("确认只读浏览", "Confirm read-only browse")
        } else if self.selected.is_some() {
            a.label("所选文件", "Selected file")
        } else {
            a.label("浏览 WebDAV 来源", "Browse WebDAV sources")
        }
    }

    fn contents(&self, a: Appearance) -> Div {
        let en = a.english();
        if let Some(browser) = &self.archive {
            return browser.contents(address, en);
        }
        let body = div().flex().flex_col().flex_none().gap(px(6.));
        if self.playing.is_some() {
            return body
                .child(a.label(
                    "当前窗口持有所选媒体的临时点播授权。",
                    "This window holds a temporary playback lease for the selected media.",
                ))
                .child(hint(a.label(
                    "断开会立即停播并清理临时文件。返回播放会保留授权，直至换片、关闭窗口或授权到期。",
                    "Disconnecting stops playback and cleans up temporary files immediately. Returning keeps the lease until track change, window close, or expiry.",
                )));
        }
        if self.direct_cancel.is_some() {
            if let Some(progress) = self.media_progress {
                let status = progress.description(en);
                return body.child(
                    div()
                        .id("source-playback-status")
                        .role(Role::Status)
                        .aria_label(status.clone())
                        .text_color(rgb(SECONDARY))
                        .child(status),
                );
            }
            return body.child(hint(a.label(
                "正在核对直链来源并读取到本次会话的私有临时目录。取消会中止请求并清理临时文件。",
                "Verifying direct URL and staging into this session's private temp directory. Cancel aborts and cleans up.",
            )));
        }
        if let Some(direct) = &self.direct_review {
            return body
                .child(address(&direct.canonical_origin_path()))
                .when_some(direct.redirected_from(), |body, from| {
                    body.child(hint(if en {
                        format!("Redirected from: {from}")
                    } else {
                        format!("重定向自：{from}")
                    }))
                })
                .child(hint(direct.warning(en)))
                .child(a.label(
                    "同意后仅按范围读取此地址（最多 32 MiB，需强版本标识）并写入本次会话的私有临时目录。",
                    "Approval fetches only this URL by byte range (up to 32 MiB with a strong ETag) into this session's private temp directory.",
                ))
                .child(hint(a.label(
                    "跨来源重定向会自动清除凭据并再次确认。仅限本窗口，不写入播放列表导出或本地库。",
                    "Cross-origin redirects strip credentials and ask for fresh approval. Window-scoped only; never exported to playlists.",
                )));
        }
        if let Some(review) = &self.review {
            return body
                .child(address(review.folder.url().as_str()))
                .child(hint(review.warning(en)))
                .child(a.label(
                    "允许在此目录及子目录中逐层列出名称、大小和版本。打开文件前会再次确认。",
                    "Allows listing names, sizes, and revisions one level at a time in this folder and subfolders. Opening a file requires a second approval.",
                ))
                .child(hint(a.label(
                    "仅限本窗口，30 分钟后到期。关闭浏览或断开会撤销授权。点播期间可在来源中手动断开。",
                    "Limited to this window for 30 minutes. Closing or disconnecting revokes access. You can disconnect during playback from Sources.",
                )));
        }
        let Some(session) = &self.session else {
            return body
                .child(a.label("WebDAV 目录地址", "WebDAV folder or direct media URL"))
                .child(self.field.clone())
                .child(hint(a.label(
                    "仅支持匿名访问。请勿输入账号、密码或带密钥的链接。",
                    "Anonymous access only. Do not enter usernames, passwords, or secret-bearing links.",
                )))
                .child(hint(a.label(
                    "公网使用 HTTPS。内网请填写 IP 地址和端口。检查地址时不会连接。也可单独选择本地 ZIP / CBZ。",
                    "Use HTTPS for public hosts, or IP and port for local networks. Checking never connects. You may also inspect a local ZIP / CBZ.",
                )));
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
                    .child(playlist.summary(en))
                    .child(address(session.folder().url().as_str()))
                    .child(hint(a.label(
                        "确认后逐段读取并核对 SHA-256，最多将 16 MiB 媒体写入本次会话的私有临时目录后播放。在来源中停止并断开、换片、退出或授权到期后清理。",
                        "After approval, each segment is read and SHA-256 verified (up to 16 MiB total) in this session's private temp directory. Cleaned up on stop/disconnect, track change, exit, or expiry.",
                    )));
                for (index, (name, bytes)) in playlist.entries().enumerate() {
                    let seg = if en {
                        format!("Segment {} · {bytes} bytes", index + 1)
                    } else {
                        format!("第 {} 段 · {bytes} 字节", index + 1)
                    };
                    body = body.child(hint(seg)).child(address(name));
                }
                return body;
            }
            if self.reading.is_some() {
                if let Some(progress) = self.media_progress {
                    let status = progress.description(en);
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
                    return body.child(hint(a.label(
                        "正在按本次授权读取 HLS 内容。取消将中止当前请求并清理临时文件。",
                        "Reading authorized HLS content. Cancel aborts the request and cleans up temporary files.",
                    )));
                }
                return body.child(hint(if en {
                    format!(
                        "Reading {size} bytes by range into this session's private temp directory. Cancel cleans up this read."
                    )
                } else {
                    format!("正按范围读取 {size} 字节到本次会话的私有临时目录。取消会清理本次读取。")
                }));
            }
            if let Some(save) = &self.save {
                let status = save.description(*size, en);
                return body
                    .when_some(save.target(), |body, path| {
                        body.child(hint(if save.second_target().is_some() {
                            a.label("保存目标 1", "Save target 1")
                        } else {
                            a.label("保存目标", "Save target")
                        }))
                        .child(address(path))
                    })
                    .when_some(save.second_target(), |body, path| {
                        body.child(hint(a.label("保存目标 2", "Save target 2")))
                            .child(address(path))
                    })
                    .child(
                        div()
                            .id("source-save-status")
                            .role(Role::Status)
                            .aria_label(status.clone())
                            .child(status),
                    )
                    .child(hint(if save.second_target().is_some() {
                        a.label(
                            "可写的持久普通资料可在所有未完成项暂停后保留允许续传的断点。关闭或断开会清理未保留的临时文件，已保存的文件不受影响。",
                            "Writable persistent profiles can keep resumable checkpoints once unfinished targets are paused. Closing or disconnecting removes unkept temp files without affecting saved files.",
                        )
                    } else {
                        a.label(
                            "仅可写的持久普通资料支持跨重启保留断点。取消、关闭或断开会清理本次未保留的临时文件。",
                            "Only writable persistent profiles keep checkpoints across restarts. Cancelling, closing, or disconnecting removes unkept temporary files.",
                        )
                    }));
            }
            let playback = if self.manifest_selected() {
                if self
                    .selected
                    .is_some_and(|index| media::offered(session, index))
                {
                    a.label(
                        "首次仅读取清单，确认分片后才读取媒体。仅支持本地直连的 HLS 点播。清单最多 64 KiB，声明时长最多 30 分钟。最多 32 个同目录、按 SHA-256 命名的 TS 分片（H.264 或 AAC），每段最多 8 MiB，合计最多 16 MiB。不支持直播、加密或外部地址。",
                        "First reads only the manifest; segments require a second approval. Supports confirmed-local HLS VOD up to 64 KiB manifest, 30 min duration, and 32 same-directory SHA-256 TS segments (8 MiB each, 16 MiB total).",
                    )
                } else {
                    a.label(
                        "HLS 仅支持已确认的本地直连目录和 64 KiB 以内的非空清单，文件须有明确版本。",
                        "HLS requires a confirmed local folder, a non-empty manifest up to 64 KiB, and a strong file revision.",
                    )
                }
            } else if *size <= media::MAX_BYTES {
                a.label(
                    "点播会先按范围读取整个文件，写入本次会话的私有临时目录。仅支持 32 MiB 内的标准 16 位 PCM WAV 和自含 MP4（H.264、HEVC 或 AAC）。在“浏览 WebDAV 来源”中停止并断开，或换片、退出、授权到期后清理。",
                    "Playback reads the verified file by range into this session's private temp directory (up to 32 MiB standard 16-bit PCM WAV or self-contained MP4). Cleaned up on stop/disconnect, track change, exit, or expiry.",
                )
            } else {
                a.label(
                    "文件超过 32 MiB，无法临时点播。",
                    "File exceeds 32 MiB and cannot be played temporarily.",
                )
            };
            let version_line = if en {
                format!("Selected revision is {size} bytes.")
            } else {
                format!("所选版本共 {size} 字节。")
            };
            return body
                .child(version_line)
                .child(hint(playback))
                .child(hint(a.label(
                    "以 PDF 打开会读取整份文件并交给离线组件。另存需要单独选择位置并确认。",
                    "Opening as PDF reads the file for the offline PDF component. Saving requires choosing a destination separately.",
                )));
        }
        let body = body.child(
            div()
                .truncate()
                .child(session.folder().url().as_str().to_owned()),
        );
        if self.loading.is_some() {
            body.child(hint(a.label(
                "正在读取目录，可随时断开。",
                "Reading directory. You may disconnect at any time.",
            )))
        } else if session.rows().is_empty() {
            body.child(hint(a.label(
                "此目录没有可浏览的项目。",
                "No browsable items in this folder.",
            )))
        } else {
            let len = session.rows().len();
            let summary = if en {
                format!(
                    "Items {}–{} of {len} · Select a folder to enter or a file to review access",
                    self.offset + 1,
                    (self.offset + PAGE).min(len)
                )
            } else {
                format!(
                    "第 {}–{} 项，共 {len} 项 · 选择目录进入，选择文件查看读取范围",
                    self.offset + 1,
                    (self.offset + PAGE).min(len)
                )
            };
            body.child(hint(summary))
        }
    }

    fn label(&self, action: Action, a: Appearance) -> String {
        let en = a.english();
        match action {
            Action::Archive(command) => return command.label(self.archive.as_ref(), en),
            Action::Check => a.label("检查地址", "Check address"),
            Action::CheckDirectUrl => a.label("检查直链播放", "Check direct URL"),
            Action::Approve => a.label("同意只读浏览", "Approve read-only browse"),
            Action::ApproveDirectUrl => a.label("同意临时读取并播放", "Approve temporary playback"),
            Action::Back => a.label("返回", "Back"),
            Action::Open => a.label("允许并以 PDF 打开", "Allow & open as PDF"),
            Action::Viewers => a.label("核对查看器（不读取内容）", "Review viewers (no read)"),
            Action::Play if self.manifest_selected() => {
                a.label("仅读取 HLS 清单", "Read HLS manifest only")
            }
            Action::Play => a.label("允许临时读取并播放", "Allow temporary playback"),
            Action::Enqueue => a.label("加入下一首播放", "Queue play next"),
            Action::ApprovePlaylist => {
                a.label("允许读取列出的分片并播放", "Allow listed segments & play")
            }
            Action::CancelPlay => a.label("取消点播", "Cancel playback"),
            Action::Stop => a.label("停止点播并断开", "Stop & disconnect"),
            Action::SaveAs => a.label("另存为…", "Save as…"),
            Action::Pair(command) => return command.label(en),
            Action::ConfirmSave => a.label("确认下载", "Confirm download"),
            Action::PauseSave => a.label("暂停", "Pause"),
            Action::ResumeSave => a.label("继续下载", "Resume download"),
            Action::KeepSave => a.label("保留断点并断开", "Keep checkpoint & disconnect"),
            Action::RestoreSave => a.label("确认恢复下载", "Confirm resume"),
            Action::ReviewDiscard => a.label("核对要丢弃的断点…", "Review checkpoint to discard…"),
            Action::DiscardSave => a.label("确认丢弃此断点", "Confirm discard checkpoint"),
            Action::CancelSave => self
                .save
                .as_ref()
                .map_or(a.label("取消另存", "Cancel save"), |save| {
                    save.cancel_label(en)
                }),
            Action::Up => a.label("上级目录", "Parent folder"),
            Action::Refresh => a.label("刷新", "Refresh"),
            Action::Previous => a.label("上一页", "Previous page"),
            Action::Next => a.label("下一页", "Next page"),
            Action::Disconnect => a.label("断开", "Disconnect"),
            Action::Close if self.playing.is_some() => a.label("返回播放", "Return to playback"),
            Action::Close => a.label("关闭", "Close"),
            Action::Row(index) => {
                let Some(item) = self.session.as_ref().and_then(|s| s.rows().get(index)) else {
                    return String::new();
                };
                return match &item.target {
                    Target::Folder(_) if en => format!("Folder  {}", item.name),
                    Target::Folder(_) => format!("目录　{}", item.name),
                    Target::File {
                        size: Some(size),
                        etag: Some(_),
                        ..
                    } if en => format!("File  {} · {size} bytes", item.name),
                    Target::File {
                        size: Some(size),
                        etag: Some(_),
                        ..
                    } => format!("文件　{}　·　{size} 字节", item.name),
                    Target::File { .. } if en => format!("File  {} · Browse-only", item.name),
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
        let a = self.appearance;
        let panel = self.sources.as_ref()?;
        let heading = panel.heading(a);
        let mut body = div()
            .id(&panel.controls.first()?.1)
            .role(Role::Dialog)
            .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
            .aria_label(heading)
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
            .child(div().text_size(px(16.)).child(heading))
            .child(panel.contents(a));
        let mut footer = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .justify_end()
            .gap(px(6.));
        for (slot, (action, focus)) in panel.controls.iter().enumerate() {
            let action = *action;
            let label = panel.label(action, a);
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
                    | Action::Enqueue
                    | Action::ApprovePlaylist
                    | Action::Approve
                    | Action::ApproveDirectUrl
                    | Action::Check
                    | Action::CheckDirectUrl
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::kit::Change;
    use iris_plugin_host::webdav::Error;

    #[test]
    fn sources_messages_and_warnings_preserve_chinese_defaults_and_localize_to_english() {
        let zh = Appearance::default();
        let mut en = Appearance::default();
        en.apply(Change::Language);
        assert!(!zh.english() && en.english());

        // Preserve default Chinese strings expected by existing probes.
        assert_eq!(
            zh.label("浏览 WebDAV 来源", "Browse WebDAV sources"),
            "浏览 WebDAV 来源"
        );
        assert_eq!(
            en.label("浏览 WebDAV 来源", "Browse WebDAV sources"),
            "Browse WebDAV sources"
        );

        for err in [
            Error::Address,
            Error::Denied,
            Error::Cancelled,
            Error::Transport,
            Error::Limit,
            Error::Response,
        ] {
            let zh_msg = super::super::message(err, false);
            let en_msg = super::super::message(err, true);
            assert!(!zh_msg.is_empty());
            assert!(en_msg.is_ascii() && !en_msg.is_empty());
        }

        let review = super::super::session::Review::new("https://example.invalid/dav/").unwrap();
        assert_eq!(review.warning(false), "此地址只允许连接到公网 HTTPS 服务。");
        assert!(review.warning(true).is_ascii());
        assert!(review.warning(true).contains("public HTTPS"));
    }
}
