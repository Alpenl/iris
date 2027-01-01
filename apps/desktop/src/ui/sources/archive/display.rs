//! A mounted preview owns one window's image. Losing the selection,
//! permission or dialog releases that exact atlas entry.
use super::{Action, Browser, Desktop, Stage, worker};
use crate::ui::kit::{
    self, Appearance, BannerTone, Glyph, IconSize, ThemeTokens, breadcrumb_bar, breadcrumb_sep,
    ellipsis_text, hstack, icons, vstack,
};
use futures::channel::oneshot;
use gpui::{
    Context, Div, FontWeight, ObjectFit, RenderImage, Role, Window, div, img, prelude::*, px,
};
use std::sync::Arc;

pub(super) enum Preview {
    Text(String),
    Image {
        image: Arc<RenderImage>,
        _retire: oneshot::Sender<()>,
    },
}

impl Preview {
    pub(super) fn mount(
        preview: worker::Preview,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) -> Self {
        match preview {
            worker::Preview::Text(text) => Self::Text(text),
            worker::Preview::Image(pixels) => {
                let image = Arc::new(RenderImage::new([image::Frame::new(pixels)]));
                let release = image.clone();
                let (retire, retired) = oneshot::channel();
                cx.spawn_in(window, async move |weak, cx| {
                    let _ = retired.await;
                    let _ = weak.update_in(cx, |_, window, _| {
                        let _ = window.drop_image(release);
                    });
                })
                .detach();
                Self::Image {
                    image,
                    _retire: retire,
                }
            }
        }
    }
}

impl Action {
    pub(in crate::ui::sources) fn label(self, browser: Option<&Browser>, en: bool) -> String {
        let (zh, english) = match self {
            Self::Pick => ("选择本地 ZIP / CBZ", "Choose local ZIP / CBZ"),
            #[cfg(feature = "devtools")]
            Self::Probe => (
                "联网核对 ZIP / CBZ 大小和版本（HEAD）",
                "Check ZIP / CBZ size and version online (HEAD)",
            ),
            Self::Browse => ("查看 ZIP / CBZ 权限", "Review ZIP / CBZ access"),
            Self::Approve => ("允许只读目录", "Allow read-only index"),
            Self::Preview => ("允许预览此项", "Allow item preview"),
            #[cfg(feature = "devtools")]
            Self::Play => ("校验并播放离线包", "Verify and play offline"),
            Self::Next => ("下一页", "Next page"),
            Self::Previous => ("上一页", "Previous page"),
            Self::Back if matches!(browser.map(|b| &b.stage), Some(Stage::Book(book)) if book.selected.is_none()) => {
                ("返回上级目录", "Parent folder")
            }
            Self::Back => ("返回压缩包目录", "Back to archive index"),
            Self::Exit if browser.is_some_and(|b| b.work.is_some()) => {
                ("取消并退出压缩包", "Cancel & exit archive")
            }
            Self::Exit => ("退出压缩包", "Exit archive"),
            Self::Row(index) => {
                let Some(Stage::Book(book)) = browser.filter(|b| b.live()).map(|b| &b.stage) else {
                    return String::new();
                };
                let Some(row) = book.directory.rows.get(index) else {
                    return String::new();
                };
                let Some(slot) = book.page.visible().iter().position(|&i| i == index) else {
                    return String::new();
                };
                let number = book.page.offset + slot + 1;
                let Some(name) = row.name.strip_prefix(&book.page.prefix) else {
                    return String::new();
                };
                let sep = if en { "  " } else { "　" };
                if let Some((folder, _)) = name.split_once('/') {
                    let kind = if en { "Folder" } else { "目录" };
                    return format!("{number}{sep}{kind}{sep}{folder}");
                }
                let unit = if en { "bytes" } else { "字节" };
                let status = match (row.eligible(), en) {
                    (true, _) => "",
                    (false, true) => " · Browse-only",
                    (false, false) => " · 仅浏览",
                };
                return format!("{number}{sep}{name} · {} {unit}{status}", row.size);
            }
        };
        (if en { english } else { zh }).to_owned()
    }
}

pub(in crate::ui::sources) fn lead(text: impl Into<gpui::SharedString>, t: ThemeTokens) -> Div {
    div()
        .text_size(t.text_md)
        .text_color(t.text)
        .child(text.into())
}

pub(in crate::ui::sources) fn note(text: impl Into<gpui::SharedString>, t: ThemeTokens) -> Div {
    div()
        .text_size(t.text_sm)
        .text_color(t.text_dim)
        .child(text.into())
}

fn archive_breadcrumbs(prefix: &str, en: bool, t: ThemeTokens) -> Div {
    let segments: Vec<&str> = prefix
        .trim_end_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    let style = |cur: bool| {
        (
            if cur {
                FontWeight::MEDIUM
            } else {
                FontWeight::NORMAL
            },
            if cur { t.text } else { t.text_muted },
        )
    };
    let (root_w, root_c) = style(segments.is_empty());
    let root_text = if en {
        "Archive root"
    } else {
        "压缩包根目录"
    };
    let mut bar = breadcrumb_bar(t).child(
        hstack(6.)
            .flex_none()
            .child(icons::muted(Glyph::Layers, IconSize::Sm, t))
            .child(
                div()
                    .text_size(t.text_sm)
                    .font_weight(root_w)
                    .text_color(root_c)
                    .child(root_text),
            ),
    );
    let last = segments.len().saturating_sub(1);
    for (idx, seg) in segments.into_iter().enumerate() {
        let (w, c) = style(idx == last);
        bar = bar.child(breadcrumb_sep(t)).child(
            ellipsis_text(seg.to_owned())
                .max_w(px(160.))
                .text_size(t.text_sm)
                .font_weight(w)
                .text_color(c),
        );
    }
    bar
}

impl Browser {
    pub(in crate::ui::sources) fn heading(&self, en: bool) -> &'static str {
        let (zh, english) = match &self.stage {
            Stage::Picking => ("选择 ZIP / CBZ", "Choose ZIP / CBZ"),
            #[cfg(feature = "devtools")]
            Stage::Probing => ("核对 ZIP / CBZ 地址", "Check ZIP / CBZ address"),
            Stage::Review(_) if self.work.is_some() => {
                ("正在查看压缩包目录", "Reading archive index")
            }
            Stage::Review(_) => ("确认只读压缩包", "Confirm read-only archive"),
            Stage::Book(book) if book.preview.is_some() => ("压缩包预览", "Archive preview"),
            Stage::Book(book) if book.selected.is_some() => ("所选条目", "Selected entry"),
            Stage::Book(_) => ("压缩包目录", "Archive index"),
        };
        if en { english } else { zh }
    }

    pub(in crate::ui::sources) fn contents(
        &self,
        address: impl Fn(&str) -> Div,
        a: Appearance,
    ) -> Div {
        let (en, t) = (a.english(), a.tokens());
        let note_l = |zh, english| note(a.label(zh, english), t);
        let body = vstack(12.).flex_none();
        if !self.live() {
            let msg = a.label(
                "授权已失效，请退出并重新选择。",
                "Authorization expired. Exit and select again.",
            );
            return body.child(kit::status_banner(
                "archive-expired",
                msg,
                BannerTone::Danger,
                t,
            ));
        }
        if self.work.is_some() {
            let notice = match self.stage {
                #[cfg(feature = "devtools")]
                Stage::Book(_) if self.package().is_some() => a.label(
                    "正在离线核对时间线、分片和字幕，可取消。",
                    "Checking timeline, segments and captions offline. You can cancel.",
                ),
                #[cfg(feature = "devtools")]
                Stage::Probing => a.label(
                    "正在核对文件大小和版本，未读取压缩包内容。",
                    "Checking file size and version without reading the archive body.",
                ),
                Stage::Picking => a.label(
                    "请选择单个本地文件。正在核对所选文件…",
                    "Choose a single local file. Checking selection…",
                ),
                Stage::Review(_) => a.label(
                    "正在只读检查目录，不会将文件解压到磁盘。",
                    "Reading archive index only; nothing will be extracted to disk.",
                ),
                _ => a.label(
                    "正在仅读取已选条目，可取消并退出。",
                    "Reading only the selected entry. You may cancel and exit.",
                ),
            };
            return body.child(kit::status_banner(
                "archive-pending",
                notice,
                BannerTone::Accent,
                t,
            ));
        }
        let book = match &self.stage {
            Stage::Review(file) => {
                let summary = if en {
                    format!(
                        "Archive is {} bytes. Inspect index first; each entry preview requires separate approval.",
                        file.size
                    )
                } else {
                    format!(
                        "文件共 {} 字节。先检查目录，预览每项前单独确认。",
                        file.size
                    )
                };
                return body
                    .child(address(&file.title))
                    .child(lead(summary, t))
                    .child(note_l(
                        "目录最多 4 MiB、4096 项。远端仅请求末尾 22 字节及目录范围，拒绝整包响应。本地文件有备注时还会检查末尾最多 65,557 字节。",
                        "Index capped at 4 MiB and 4,096 entries. Remote requests read only the trailing 22 bytes and index range, rejecting full-archive responses.",
                    ))
                    .child(note_l(
                        "仅支持无加密的 ZIP32（存储或 DEFLATE）。单项压缩前后各限 32 MiB，累计展开限 1 GiB。",
                        "Supports unencrypted ZIP32 (Store or DEFLATE) up to 32 MiB per entry and 1 GiB total uncompressed.",
                    ))
                    .child(note_l(
                        "仅此窗口有效，最长 30 分钟。退出或断开会撤销授权。不保存、不调用外部应用。",
                        "Scoped to this window for up to 30 minutes. Exiting or disconnecting revokes access. Never saves or launches external apps.",
                    ));
            }
            Stage::Book(book) => book,
            _ => return body,
        };
        let Some(row) = book.row() else {
            #[cfg(feature = "devtools")]
            let body = body.when(self.package().is_some(), |b| b.child(note_l(
                "可在断网状态下核对并播放整个离线包。仅将校验通过的音视频写入私有临时目录，停播后清理。不会跟随清单中的链接。",
                "Verify and play the entire package offline. Only verified media is staged privately and cleared on stop. No playlist links are followed.",
            )));
            return body
                .child(archive_breadcrumbs(&book.page.prefix, en, t))
                .when(book.page.len() == 0, |b| {
                    b.child(note_l(
                        "没有可列出的普通文件。",
                        "No regular files to list.",
                    ))
                });
        };
        let body = body.child(address(&row.name));
        if let Some(preview) = &book.preview {
            let box_frame = |id: &'static str, role, label| {
                div()
                    .id(id)
                    .role(role)
                    .aria_label(label)
                    .w_full()
                    .rounded(t.r_md)
                    .bg(t.bg)
                    .border_1()
                    .border_color(t.line)
            };
            return match preview {
                Preview::Image { image, .. } => body.child(
                    box_frame(
                        "archive-image",
                        Role::Image,
                        format!("{} · {}", a.label("图片预览", "Image preview"), row.name),
                    )
                    .h(px(326.))
                    .overflow_hidden()
                    .child(
                        img(image.clone())
                            .size_full()
                            .object_fit(ObjectFit::Contain),
                    ),
                ),
                Preview::Text(text) => body.child(
                    box_frame(
                        "archive-text",
                        Role::Document,
                        format!("{} · {}", a.label("纯文本预览", "Text preview"), row.name),
                    )
                    .aria_value(text.clone())
                    .max_h(px(320.))
                    .overflow_y_scroll()
                    .p(px(10.))
                    .font_family(t.font_mono)
                    .text_size(t.text_sm)
                    .text_color(t.text)
                    .child(text.clone()),
                ),
            };
        }
        let body = body.child(lead(
            if en {
                format!(
                    "Compressed {} bytes, uncompressed {} bytes.",
                    row.packed, row.size
                )
            } else {
                format!("压缩数据 {} 字节，展开后 {} 字节。", row.packed, row.size)
            },
            t,
        ));
        if !row.eligible() {
            return body.child(note_l(
                "空文件或压缩前后任一大小超过 8 MiB，仅可查看目录。",
                "Empty entry or size exceeds 8 MiB; index-only.",
            ));
        }
        body.child(note_l(
            "确认后读取此项和最多 5,166 字节的文件头等校验数据，仅在内存预览。",
            "After approval, reads this entry plus up to 5,166 header bytes for in-memory preview only.",
        ))
        .child(note_l(
            "仅限静态 PNG / JPEG（最多 800 万像素，单边 8192）和 UTF-8 纯文本（最多 16 KiB、512 行，每行不超过 512 个字符）。",
            "Limited to static PNG/JPEG (up to 8 MP, max edge 8192) and UTF-8 plain text (up to 16 KiB, 512 lines).",
        ))
    }
}
