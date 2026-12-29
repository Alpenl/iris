//! A mounted preview owns one window's image. Losing the selection,
//! permission or dialog releases that exact atlas entry.
use super::{Action, Browser, Desktop, Stage, worker};
use crate::ui::SECONDARY;
use futures::channel::oneshot;
use gpui::{Context, Div, ObjectFit, RenderImage, Role, Window, div, img, prelude::*, px, rgb};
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
    pub(in crate::ui::sources) fn label(self, browser: Option<&Browser>) -> String {
        match self {
            Self::Pick => "选择本地 ZIP / CBZ…",
            Self::Browse => "查看 ZIP / CBZ 权限…",
            Self::Approve => "允许只读目录",
            Self::Preview => "允许预览此项",
            Self::Next => "下一页",
            Self::Previous => "上一页",
            Self::Back if matches!(browser.map(|b| &b.stage), Some(Stage::Book(book)) if book.selected.is_none()) => "返回上级目录",
            Self::Back => "返回压缩包目录",
            Self::Exit if browser.is_some_and(|b| b.work.is_some()) => "取消并退出压缩包",
            Self::Exit => "退出压缩包",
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
                let name = &row.name[book.page.prefix.len()..];
                if let Some((folder, _)) = name.split_once('/') {
                    return format!("{number}　目录　{folder}");
                }
                let status = if row.eligible() { "" } else { " · 仅浏览" };
                return format!("{number}　{name} · {} 字节{status}", row.size);
            }
        }
        .to_owned()
    }
}

fn hint(text: &'static str) -> Div {
    div().text_color(rgb(SECONDARY)).child(text)
}

impl Browser {
    pub(in crate::ui::sources) fn heading(&self) -> &'static str {
        match &self.stage {
            Stage::Picking => "选择 ZIP / CBZ",
            Stage::Review(_) if self.work.is_some() => "正在查看压缩包目录",
            Stage::Review(_) => "确认只读压缩包",
            Stage::Book(book) if book.preview.is_some() => "压缩包预览",
            Stage::Book(book) if book.selected.is_some() => "所选条目",
            Stage::Book(_) => "压缩包目录",
        }
    }

    pub(in crate::ui::sources) fn contents(&self, address: impl Fn(&str) -> Div) -> Div {
        let body = div().flex().flex_col().flex_none().gap(px(6.));
        if !self.live() {
            return body.child("授权已失效，请退出并重新选择。");
        }
        if self.work.is_some() {
            let notice = match self.stage {
                Stage::Picking => "请选择单个本地文件。正在核对所选文件…",
                Stage::Review(_) => "正在只读检查目录，不会将文件解压到磁盘。",
                _ => "正在仅读取已选条目，可取消并退出。",
            };
            return body.child(
                div()
                    .id("archive-pending")
                    .role(Role::Status)
                    .aria_label(notice)
                    .child(notice),
            );
        }
        let book = match &self.stage {
            Stage::Review(file) => return body.child(address(&file.title))
                .child(format!("文件共 {} 字节。先检查目录，预览每项前单独确认。", file.size))
                .child(hint("目录最多 4 MiB、4096 项。远端仅请求末尾 22 字节及目录范围，拒绝整包响应。本地文件有备注时还会检查末尾最多 65,557 字节。"))
                .child(hint("仅支持无加密的 ZIP32（存储或 DEFLATE）。单项压缩前后各限 32 MiB，累计展开限 1 GiB。"))
                .child(hint("仅此窗口有效，最长 30 分钟。退出或断开会撤销授权。不保存、不调用外部应用。")),
            Stage::Book(book) => book,
            _ => return body,
        };
        let Some(row) = book.row() else {
            let count = book.page.len();
            if count == 0 {
                return body.child("没有可列出的普通文件。");
            }
            return body
                .when(!book.page.prefix.is_empty(), |body| {
                    body.child(address(&book.page.prefix))
                })
                .child(format!(
                    "第 {}–{} 项，共 {count} 项。选择目录进入，选择文件查看读取范围。",
                    book.page.offset + 1,
                    book.page.offset + book.page.visible().len()
                ));
        };
        let body = body.child(address(&row.name));
        if let Some(preview) = &book.preview {
            return match preview {
                Preview::Image { image, .. } => body.child(
                    div()
                        .id("archive-image")
                        .role(Role::Image)
                        .aria_label(format!("图片预览 · {}", row.name))
                        .w_full()
                        .h(px(326.))
                        .bg(rgb(0x101113))
                        .child(
                            img(image.clone())
                                .size_full()
                                .object_fit(ObjectFit::Contain),
                        ),
                ),
                Preview::Text(text) => body.child(
                    div()
                        .id("archive-text")
                        .role(Role::Document)
                        .aria_label(format!("纯文本预览 · {}", row.name))
                        .aria_value(text.clone())
                        .child(text.clone()),
                ),
            };
        }
        let body = body.child(format!(
            "压缩数据 {} 字节，展开后 {} 字节。",
            row.packed, row.size
        ));
        if row.eligible() {
            body.child(hint(
                "确认后读取此项和最多 5,166 字节的文件头等校验数据，仅在内存预览。",
            ))
            .child(hint(
                "仅限静态 PNG / JPEG（最多 800 万像素，单边 8192）和 UTF-8 纯文本（最多 16 KiB、512 行，每行不超过 512 个字符）。",
            ))
        } else {
            body.child(hint("空文件或压缩前后任一大小超过 8 MiB，仅可查看目录。"))
        }
    }
}
