//! A mounted preview owns one window's image. Losing the selection,
//! permission or dialog releases that exact atlas entry.
use super::{Action, Browser, Desktop, Stage, worker};
use crate::ui::kit::{
    self, Appearance, BadgeTone, BannerTone, Glyph, IconSize, ThemeTokens, badge, breadcrumb_bar,
    breadcrumb_sep, ellipsis_text, hbetween, hstack, icons, inset_card, vstack,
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
        match (self, en) {
            (Self::Pick, false) => "选择本地 ZIP / CBZ…",
            (Self::Pick, true) => "Choose local ZIP / CBZ…",
            (Self::Browse, false) => "查看 ZIP / CBZ 权限…",
            (Self::Browse, true) => "Review ZIP / CBZ access…",
            (Self::Approve, false) => "允许只读目录",
            (Self::Approve, true) => "Allow read-only index",
            (Self::Preview, false) => "允许预览此项",
            (Self::Preview, true) => "Allow item preview",
            (Self::Next, false) => "下一页",
            (Self::Next, true) => "Next page",
            (Self::Previous, false) => "上一页",
            (Self::Previous, true) => "Previous page",
            (Self::Back, false)
                if matches!(browser.map(|b| &b.stage), Some(Stage::Book(book)) if book.selected.is_none()) =>
            {
                "返回上级目录"
            }
            (Self::Back, true)
                if matches!(browser.map(|b| &b.stage), Some(Stage::Book(book)) if book.selected.is_none()) =>
            {
                "Parent folder"
            }
            (Self::Back, false) => "返回压缩包目录",
            (Self::Back, true) => "Back to archive index",
            (Self::Exit, false) if browser.is_some_and(|b| b.work.is_some()) => "取消并退出压缩包",
            (Self::Exit, true) if browser.is_some_and(|b| b.work.is_some()) => {
                "Cancel & exit archive"
            }
            (Self::Exit, false) => "退出压缩包",
            (Self::Exit, true) => "Exit archive",
            (Self::Row(index), _) => {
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
                    return if en {
                        format!("{number}  Folder  {folder}")
                    } else {
                        format!("{number}　目录　{folder}")
                    };
                }
                if en {
                    let status = if row.eligible() { "" } else { " · Browse-only" };
                    return format!("{number}  {name} · {} bytes{status}", row.size);
                }
                let status = if row.eligible() { "" } else { " · 仅浏览" };
                return format!("{number}　{name} · {} 字节{status}", row.size);
            }
        }
        .to_owned()
    }
}

fn note(text: impl Into<gpui::SharedString>, t: ThemeTokens) -> Div {
    div()
        .text_size(t.text_sm)
        .text_color(t.text_dim)
        .child(text.into())
}

fn format_size_short(bytes: u64) -> String {
    const KIB: f64 = 1024.;
    const MIB: f64 = 1024. * 1024.;
    const GIB: f64 = 1024. * 1024. * 1024.;
    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if b < MIB {
        format!("{:.1} KiB", b / KIB)
    } else if b < GIB {
        format!("{:.1} MiB", b / MIB)
    } else {
        format!("{:.2} GiB", b / GIB)
    }
}

fn archive_breadcrumbs(prefix: &str, en: bool, t: ThemeTokens) -> Div {
    let segments: Vec<&str> = prefix
        .trim_end_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    let mut bar = breadcrumb_bar(t).child(
        hstack(4.)
            .flex_none()
            .child(icons::accent(Glyph::Layers, IconSize::Sm, t))
            .child(
                div()
                    .text_size(t.text_sm)
                    .font_weight(if segments.is_empty() {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if segments.is_empty() {
                        t.text
                    } else {
                        t.text_muted
                    })
                    .child(if en {
                        "Archive root"
                    } else {
                        "压缩包根目录"
                    }),
            ),
    );
    let last = segments.len().saturating_sub(1);
    for (idx, seg) in segments.into_iter().enumerate() {
        let current = idx == last;
        bar = bar.child(breadcrumb_sep(t)).child(
            ellipsis_text(seg.to_owned())
                .max_w(px(160.))
                .text_size(t.text_sm)
                .font_weight(if current {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if current { t.text } else { t.text_muted }),
        );
    }
    div()
        .w_full()
        .px(px(10.))
        .py(px(6.))
        .rounded(t.r_sm)
        .bg(t.bg)
        .border_1()
        .border_color(t.line)
        .child(bar)
}

impl Browser {
    pub(in crate::ui::sources) fn heading(&self, en: bool) -> &'static str {
        match (&self.stage, en) {
            (Stage::Picking, false) => "选择 ZIP / CBZ",
            (Stage::Picking, true) => "Choose ZIP / CBZ",
            (Stage::Review(_), false) if self.work.is_some() => "正在查看压缩包目录",
            (Stage::Review(_), true) if self.work.is_some() => "Reading archive index",
            (Stage::Review(_), false) => "确认只读压缩包",
            (Stage::Review(_), true) => "Confirm read-only archive",
            (Stage::Book(book), false) if book.preview.is_some() => "压缩包预览",
            (Stage::Book(book), true) if book.preview.is_some() => "Archive preview",
            (Stage::Book(book), false) if book.selected.is_some() => "所选条目",
            (Stage::Book(book), true) if book.selected.is_some() => "Selected entry",
            (Stage::Book(_), false) => "压缩包目录",
            (Stage::Book(_), true) => "Archive index",
        }
    }

    pub(in crate::ui::sources) fn contents(
        &self,
        address: impl Fn(&str) -> Div,
        a: Appearance,
    ) -> Div {
        let en = a.english();
        let t = a.tokens();
        let label = |zh: &'static str, english: &'static str| if en { english } else { zh };
        let body = vstack(8.).flex_none();
        if !self.live() {
            return body.child(kit::status_banner(
                "archive-expired",
                label(
                    "授权已失效，请退出并重新选择。",
                    "Authorization expired. Exit and select again.",
                ),
                BannerTone::Danger,
                t,
            ));
        }
        if self.work.is_some() {
            let notice = match self.stage {
                Stage::Picking => label(
                    "请选择单个本地文件。正在核对所选文件…",
                    "Choose a single local file. Checking selection…",
                ),
                Stage::Review(_) => label(
                    "正在只读检查目录，不会将文件解压到磁盘。",
                    "Reading archive index only; nothing will be extracted to disk.",
                ),
                _ => label(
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
                return body
                    .child(address(&file.title))
                    .child(
                        inset_card(6., t)
                            .child(
                                hbetween(8.)
                                    .child(
                                        div()
                                            .text_size(t.text_md)
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(t.text)
                                            .child(if en {
                                                format!(
                                                    "Archive is {} bytes. Inspect index first; each entry preview requires separate approval.",
                                                    file.size
                                                )
                                            } else {
                                                format!(
                                                    "文件共 {} 字节。先检查目录，预览每项前单独确认。",
                                                    file.size
                                                )
                                            }),
                                    )
                                    .child(badge(
                                        format_size_short(file.size),
                                        BadgeTone::Neutral,
                                        t,
                                    )),
                            )
                            .child(note(
                                label(
                                    "目录最多 4 MiB、4096 项。远端仅请求末尾 22 字节及目录范围，拒绝整包响应。本地文件有备注时还会检查末尾最多 65,557 字节。",
                                    "Index capped at 4 MiB and 4,096 entries. Remote requests read only the trailing 22 bytes and index range, rejecting full-archive responses.",
                                ),
                                t,
                            ))
                            .child(note(
                                label(
                                    "仅支持无加密的 ZIP32（存储或 DEFLATE）。单项压缩前后各限 32 MiB，累计展开限 1 GiB。",
                                    "Supports unencrypted ZIP32 (Store or DEFLATE) up to 32 MiB per entry and 1 GiB total uncompressed.",
                                ),
                                t,
                            ))
                            .child(note(
                                label(
                                    "仅此窗口有效，最长 30 分钟。退出或断开会撤销授权。不保存、不调用外部应用。",
                                    "Scoped to this window for up to 30 minutes. Exiting or disconnecting revokes access. Never saves or launches external apps.",
                                ),
                                t,
                            )),
                    );
            }
            Stage::Book(book) => book,
            _ => return body,
        };
        let Some(row) = book.row() else {
            let count = book.page.len();
            let header = archive_breadcrumbs(&book.page.prefix, en, t);
            if count == 0 {
                return body.child(header).child(inset_card(4., t).child(note(
                    label("没有可列出的普通文件。", "No regular files to list."),
                    t,
                )));
            }
            return body.child(header).child(
                hbetween(8.)
                    .child(note(
                        if en {
                            format!(
                                "Items {}–{} of {count} · Select a folder to enter or a file to review access",
                                book.page.offset + 1,
                                book.page.offset + book.page.visible().len()
                            )
                        } else {
                            format!(
                                "第 {}–{} 项，共 {count} 项 · 选择目录进入，选择文件查看读取范围",
                                book.page.offset + 1,
                                book.page.offset + book.page.visible().len()
                            )
                        },
                        t,
                    ))
                    .child(badge(format!("{count}"), BadgeTone::Neutral, t)),
            );
        };
        let body = body.child(address(&row.name));
        if let Some(preview) = &book.preview {
            return match preview {
                Preview::Image { image, .. } => body.child(
                    div()
                        .id("archive-image")
                        .role(Role::Image)
                        .aria_label(if en {
                            format!("Image preview · {}", row.name)
                        } else {
                            format!("图片预览 · {}", row.name)
                        })
                        .w_full()
                        .h(px(326.))
                        .rounded(t.r_md)
                        .bg(t.bg)
                        .border_1()
                        .border_color(t.line)
                        .overflow_hidden()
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
                        .aria_label(if en {
                            format!("Text preview · {}", row.name)
                        } else {
                            format!("纯文本预览 · {}", row.name)
                        })
                        .aria_value(text.clone())
                        .w_full()
                        .max_h(px(320.))
                        .overflow_y_scroll()
                        .p(px(10.))
                        .rounded(t.r_md)
                        .bg(t.bg)
                        .border_1()
                        .border_color(t.line)
                        .font_family(t.font_mono)
                        .text_size(t.text_sm)
                        .text_color(t.text)
                        .child(text.clone()),
                ),
            };
        }
        let meta = inset_card(6., t)
            .child(
                hbetween(8.)
                    .child(
                        div()
                            .text_size(t.text_md)
                            .text_color(t.text)
                            .child(if en {
                                format!(
                                    "Compressed {} bytes, uncompressed {} bytes.",
                                    row.packed, row.size
                                )
                            } else {
                                format!("压缩数据 {} 字节，展开后 {} 字节。", row.packed, row.size)
                            }),
                    )
                    .child(
                        hstack(4.)
                            .flex_none()
                            .child(badge(format_size_short(row.packed), BadgeTone::Muted, t))
                            .child(badge(format_size_short(row.size), BadgeTone::Neutral, t)),
                    ),
            )
            .when(row.eligible(), |card| {
                card.child(note(
                    label(
                        "确认后读取此项和最多 5,166 字节的文件头等校验数据，仅在内存预览。",
                        "After approval, reads this entry plus up to 5,166 header bytes for in-memory preview only.",
                    ),
                    t,
                ))
                .child(note(
                    label(
                        "仅限静态 PNG / JPEG（最多 800 万像素，单边 8192）和 UTF-8 纯文本（最多 16 KiB、512 行，每行不超过 512 个字符）。",
                        "Limited to static PNG/JPEG (up to 8 MP, max edge 8192) and UTF-8 plain text (up to 16 KiB, 512 lines).",
                    ),
                    t,
                ))
            })
            .when(!row.eligible(), |card| {
                card.child(note(
                    label(
                        "空文件或压缩前后任一大小超过 8 MiB，仅可查看目录。",
                        "Empty entry or size exceeds 8 MiB; index-only.",
                    ),
                    t,
                ))
            });
        body.child(meta)
    }
}
