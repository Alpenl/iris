//! A frame belongs to one occurrence in an immutable note revision. The
//! export may deduplicate files, but this view keeps every source position.
use super::{Appearance, Context, Desktop, Selection, Window, source::Document};
use crate::ui::kit::{
    BadgeTone, Glyph, IconSize, badge, ellipsis_text, hbetween, hstack, icons, keycap, panel_card,
};
use futures::channel::oneshot;
use gpui::{
    AnyElement, FocusHandle, FontWeight, ObjectFit, RenderImage, Role, ScrollHandle, div, img,
    prelude::*, px,
};
use iris_base::text::is_control_or_bidi;
use iris_data::annotations::FrameIssue;
use std::{collections::BTreeSet, sync::Arc};

pub(super) struct Reference {
    pub line: usize,
    pub digest: String,
    label: String,
}

impl Reference {
    pub fn new(line: usize, label: &str, digest: &str) -> Self {
        Self {
            line,
            digest: digest.to_owned(),
            label: label
                .chars()
                .take(96)
                .filter(|&c| !is_control_or_bidi(c))
                .collect(),
        }
    }

    pub fn description(&self, a: Appearance, index: usize, count: usize) -> String {
        let mut title = format!(
            "{} {} / {} · {} {}",
            a.label("帧图", "Frame"),
            index + 1,
            count,
            a.label("行", "Line"),
            self.line + 1
        );
        if !self.label.trim().is_empty() {
            title.push_str(" · ");
            title.push_str(&self.label);
        }
        title
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Location {
    pub selection: Selection,
    pub index: usize,
}

pub(super) enum Origin {
    Browse,
    Line(usize),
    Issues(Location),
}

impl Location {
    pub fn at(doc: &Document, index: usize) -> Option<Self> {
        doc.frames.get(index)?;
        Some(Self {
            selection: doc.selection,
            index,
        })
    }

    pub fn current(self, doc: &Document) -> Option<&Reference> {
        if self.selection != doc.selection {
            return None;
        }
        doc.frames.get(self.index)
    }

    // Re-enter the same occurrence when several frames share a source line.
    pub fn first(doc: &Document, prior: Option<Self>, line: Option<usize>) -> Option<Self> {
        if let Some(prior) = prior
            && prior
                .current(doc)
                .is_some_and(|r| line.is_none_or(|row| r.line == row))
        {
            return Some(prior);
        }
        let index = doc
            .frames
            .iter()
            .position(|r| line.is_none_or(|row| r.line == row))?;
        Self::at(doc, index)
    }

    pub fn adjacent(self, doc: &Document, forward: bool) -> Option<Self> {
        self.current(doc)?;
        let n = doc.frames.len();
        let index = (self.index + if forward { 1 } else { n - 1 }) % n;
        Self::at(doc, index)
    }
}

/// Report every omitted position, even when one missing file is referenced
/// more than once. The archive still identifies the file by its full digest.
pub(super) fn omitted(
    doc: &Document,
    issues: &[FrameIssue],
    english: bool,
) -> Option<(Location, String)> {
    let ids = issues
        .iter()
        .map(|issue| match issue {
            FrameIssue::Missing(id) | FrameIssue::Damaged(id) => id.as_str(),
        })
        .collect::<BTreeSet<_>>();
    let mut first = None;
    let mut rows = Vec::new();
    for (i, reference) in doc.frames.iter().enumerate() {
        if ids.contains(reference.digest.as_str()) {
            first.get_or_insert(Location {
                selection: doc.selection,
                index: i,
            });
            rows.push(if english {
                format!("Frame {} · Line {}", i + 1, reference.line + 1)
            } else {
                format!("帧图 {} · 第 {} 行", i + 1, reference.line + 1)
            });
        }
    }
    Some((first?, rows.join("\n")))
}

pub(super) enum Frame<T> {
    Image(T),
    Missing,
    Damaged,
}

pub(super) type Decoded = Frame<image::RgbaImage>;
pub(super) type Preview = Frame<Picture>;

pub(super) struct Picture {
    image: Arc<RenderImage>,
    size: (u32, u32),
    pub scale: Scale,
    _retire: oneshot::Sender<()>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Scale {
    Fit,
    Actual,
    Double,
}

impl Scale {
    pub fn next(self) -> Self {
        match self {
            Self::Fit => Self::Actual,
            Self::Actual => Self::Double,
            Self::Double => Self::Fit,
        }
    }

    fn dimensions(self, (width, height): (u32, u32)) -> Option<(u32, u32)> {
        let factor = match self {
            Self::Fit => return None,
            Self::Actual => 1,
            Self::Double => 2,
        };
        Some((width.checked_mul(factor)?, height.checked_mul(factor)?))
    }
}

impl Decoded {
    pub fn mount(self, window: &mut Window, cx: &mut Context<Desktop>) -> Preview {
        match self {
            Self::Missing => Preview::Missing,
            Self::Damaged => Preview::Damaged,
            Self::Image(pixels) => {
                let size = pixels.dimensions();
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
                Preview::Image(Picture {
                    image,
                    size,
                    scale: Scale::Fit,
                    _retire: retire,
                })
            }
        }
    }
}

impl Picture {
    pub fn render(
        &self,
        a: Appearance,
        label: String,
        focus: &FocusHandle,
        scroll: &ScrollHandle,
    ) -> AnyElement {
        let image = img(self.image.clone()).object_fit(ObjectFit::Contain);
        let image = if let Some((w, h)) = self.scale.dimensions(self.size) {
            image.flex_none().w(px(w as f32)).h(px(h as f32))
        } else {
            image.size_full()
        };
        let zoom = match self.scale {
            Scale::Fit => a.label("适应窗口", "Fit"),
            Scale::Actual => "100%",
            Scale::Double => "200%",
        };
        let (width, height) = self.size;
        let info = format!("{label} · {width} × {height} · {zoom}");
        let hint = if self.scale == Scale::Fit {
            a.label(
                "左右键切换帧图，回车缩放。",
                "Left and right change frames. Enter changes zoom.",
            )
        } else {
            a.label(
                "方向键移动图片，回车切换缩放。",
                "Arrow keys pan. Enter changes zoom.",
            )
        };
        let t = a.tokens();
        let nav_key = if self.scale == Scale::Fit {
            "←/→"
        } else {
            "↑↓←→"
        };
        panel_card(8., t)
            .flex_none()
            .child(
                hbetween(8.)
                    .w_full()
                    .flex_wrap()
                    .child(
                        hstack(6.)
                            .flex_1()
                            .min_w(px(0.))
                            .child(icons::accent(Glyph::Photo, IconSize::Sm, t))
                            .child(
                                ellipsis_text(label)
                                    .flex_1()
                                    .text_size(t.text_sm)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(t.text),
                            ),
                    )
                    .child(
                        hstack(6.)
                            .child(badge(format!("{width} × {height}"), BadgeTone::Neutral, t))
                            .child(badge(
                                zoom,
                                if self.scale == Scale::Fit {
                                    BadgeTone::Neutral
                                } else {
                                    BadgeTone::Accent
                                },
                                t,
                            )),
                    ),
            )
            .child(
                div()
                    .id(focus)
                    .role(Role::Image)
                    .track_focus(focus)
                    .accessibility_id("notes-frame-image")
                    .aria_label(info)
                    .aria_description(hint)
                    .track_scroll(scroll)
                    .overflow_scroll()
                    .h(px(246.))
                    .w_full()
                    .flex_none()
                    .rounded(t.r_sm)
                    .border_1()
                    .border_color(t.line)
                    .focus_visible(move |s| s.border_color(t.accent))
                    .bg(t.bg)
                    .child(image),
            )
            .child(
                hstack(6.)
                    .flex_wrap()
                    .child(keycap(nav_key, t))
                    .child(keycap("↵", t))
                    .child(
                        div()
                            .text_size(t.text_xs)
                            .text_color(t.text_dim)
                            .child(hint),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::Scale;

    #[test]
    fn zoom_uses_original_dimensions_and_returns_to_fit() {
        let original = (1600, 927);
        let mut current = Scale::Fit;
        for expected in [None, Some(original), Some((3200, 1854)), None] {
            assert_eq!(current.dimensions(original), expected);
            current = current.next();
        }
    }
}
