use super::{
    COMPARE, Content, Context, Desktop, KeyDownEvent, Panel, PhotoRatingFilter, Rc, Status, Window,
    command_button,
    viewport::{Direction, Frame, Side},
};
use crate::{
    startup::file_title,
    ui::kit::{
        self, Appearance, BadgeTone, ButtonSize, ButtonStyle, ButtonVariant, Glyph, IconSize,
        ThemeTokens, badge, color_dot, ellipsis_text, hstack, icons, keycap,
    },
};
use gpui::{
    Bounds, Div, FocusHandle, FontWeight, MouseButton, Rgba, Role, ScrollHandle, canvas, div,
    point, prelude::*, px, relative, rgb, size,
};
use iris_plugin_host::culling::{ColorLabel, PhotoColorFilter};

const PAGE: usize = 8;

// Theme-independent stored color-label swatches matching main (`annotations.rs`).
const fn color_swatch_hex(label: ColorLabel) -> u32 {
    match label {
        ColorLabel::Red => 0xE75654,
        ColorLabel::Orange => 0xEF913A,
        ColorLabel::Yellow => 0xE7BE43,
        ColorLabel::Green => 0x48B683,
        ColorLabel::Blue => 0x528DEA,
        ColorLabel::Purple => 0xA079D7,
        ColorLabel::Gray => 0x94979E,
    }
}

// Luminous gold on dark themes (matching main's `viewport_cards.rs`); WCAG-safe
// theme accent on light themes.
fn star_color(t: ThemeTokens) -> Rgba {
    if t.is_light { t.accent } else { rgb(0xFFCF67) }
}

fn color_short(a: Appearance, label: ColorLabel) -> &'static str {
    if a.english() {
        return label.as_str();
    }
    match label {
        ColorLabel::Red => "红",
        ColorLabel::Orange => "橙",
        ColorLabel::Yellow => "黄",
        ColorLabel::Green => "绿",
        ColorLabel::Blue => "蓝",
        ColorLabel::Purple => "紫",
        ColorLabel::Gray => "灰",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Close,
    Step(bool),
    Zoom(bool),
    Link,
    SwitchPane,
    Pan(Direction),
    Fit,
    Rate(u8),
    Replay(bool),
    Reload,
    Filter,
    Color,
    Rejects,
    Pick,
    Commit,
    Retry,
    Results,
    Back,
    Cancel,
    Page(bool),
    Restore,
    Unbind,
}

impl Action {
    fn resume_focus(self, side: Option<Side>, zoom: f32) -> Option<Self> {
        use Action::*;
        match self {
            Back => Some(Results),
            Fit => Some(Zoom(true)),
            Pan(_) if zoom == 1. => Some(Zoom(true)),
            SwitchPane if side.is_none() => Some(Link),
            Filter | Color | Rejects | Page(_) | Zoom(_) | Link | SwitchPane | Step(_) | Pan(_)
            | Reload => Some(self),
            _ => None,
        }
    }

    fn id(self) -> String {
        let name = match self {
            Self::Close => "close",
            Self::Step(false) => "previous",
            Self::Step(true) => "next",
            Self::Zoom(false) => "zoom-out",
            Self::Zoom(true) => "zoom-in",
            Self::Link => "link-zoom",
            Self::SwitchPane => "switch-pane",
            Self::Pan(Direction::Left) => "pan-left",
            Self::Pan(Direction::Right) => "pan-right",
            Self::Pan(Direction::Up) => "pan-up",
            Self::Pan(Direction::Down) => "pan-down",
            Self::Fit => "fit",
            Self::Rate(n) => return format!("photo-compare-rate-{n}"),
            Self::Replay(false) => "undo-rating",
            Self::Replay(true) => "redo-rating",
            Self::Reload => "reload",
            Self::Filter => "filter-rating",
            Self::Color => "filter-color",
            Self::Rejects => "filter-rejected",
            Self::Pick => "copy-select",
            Self::Commit => "copy-confirm",
            Self::Retry => "copy-remaining",
            Self::Results => "copy-results",
            Self::Back => "copy-results-back",
            Self::Cancel => "copy-cancel",
            Self::Page(false) => "copy-previous",
            Self::Page(true) => "copy-next",
            Self::Restore => "restore-key",
            Self::Unbind => "remove-key",
        };
        format!("photo-compare-{name}")
    }
}

pub(super) struct Controls(Vec<(Action, FocusHandle)>, ScrollHandle);

impl Controls {
    pub(super) fn new(
        actions: impl IntoIterator<Item = Action>,
        cx: &Context<Desktop>,
    ) -> Rc<Self> {
        Rc::new(Self(
            actions
                .into_iter()
                .map(|a| (a, cx.focus_handle()))
                .collect(),
            ScrollHandle::new(),
        ))
    }

    fn contains(&self, action: Action) -> bool {
        self.0.iter().any(|(key, _)| *key == action)
    }

    fn focus(&self, reverse: bool, window: &mut Window, cx: &mut Context<Desktop>) {
        let count = self.0.len();
        let at = self.0.iter().position(|(_, h)| h.is_focused(window));
        let next = at.map_or(0, |i| (i + if reverse { count - 1 } else { 1 }) % count);
        self.1.scroll_to_item(next);
        window.focus(&self.0[next].1, cx);
    }
}

fn color(a: Appearance, label: ColorLabel) -> String {
    if a.english() {
        return format!("{} label", label.as_str());
    }
    let name = match label {
        ColorLabel::Red => "红",
        ColorLabel::Orange => "橙",
        ColorLabel::Yellow => "黄",
        ColorLabel::Green => "绿",
        ColorLabel::Blue => "蓝",
        ColorLabel::Purple => "紫",
        ColorLabel::Gray => "灰",
    };
    format!("{name}色标")
}

fn next_color(filter: PhotoColorFilter) -> PhotoColorFilter {
    use ColorLabel::*;
    use PhotoColorFilter::*;
    match filter {
        Any => Unlabelled,
        Unlabelled => Label(Red),
        Label(Red) => Label(Orange),
        Label(Orange) => Label(Yellow),
        Label(Yellow) => Label(Green),
        Label(Green) => Label(Blue),
        Label(Blue) => Label(Purple),
        Label(Purple) => Label(Gray),
        Label(Gray) => Any,
    }
}

impl Panel {
    fn visible_receipt(&self) -> Option<&super::copy::Receipt> {
        self.receipt.as_ref().filter(|_| self.reading_receipt)
    }

    fn caption(&self, action: Action, a: Appearance) -> String {
        match action {
            Action::Close => a.label("关闭", "Close"),
            Action::Step(false) => a.label("上一张", "Previous"),
            Action::Step(true) => a.label("下一张", "Next"),
            Action::Zoom(false) => a.label("缩小", "Zoom out"),
            Action::Zoom(true) => a.label("放大", "Zoom in"),
            Action::Link => match self.views.active() {
                None => a.label("分开缩放", "Unlink zoom"),
                Some(Side::Left) => a.label("按左图联动", "Link to left"),
                Some(Side::Right) => a.label("按右图联动", "Link to right"),
            },
            Action::SwitchPane => match self.views.active() {
                Some(Side::Left) => a.label("调整右图", "Adjust right"),
                _ => a.label("调整左图", "Adjust left"),
            },
            Action::Pan(Direction::Left) => a.label("向左查看", "Look left"),
            Action::Pan(Direction::Right) => a.label("向右查看", "Look right"),
            Action::Pan(Direction::Up) => a.label("向上查看", "Look up"),
            Action::Pan(Direction::Down) => a.label("向下查看", "Look down"),
            Action::Fit => match self.views.active() {
                None => a.label("适应窗口", "Fit both"),
                Some(Side::Left) => a.label("左图适窗", "Fit left"),
                Some(Side::Right) => a.label("右图适窗", "Fit right"),
            },
            Action::Replay(redo) => {
                let verb = if redo {
                    a.label("重做评分", "Redo rating")
                } else {
                    a.label("撤销评分", "Undo rating")
                };
                let record = self.last_rating.as_ref().expect("mounted rating");
                return format!(
                    "{verb} {} → {} · {}",
                    record.snapshot.value().rating(),
                    record.other,
                    record.title()
                );
            }
            Action::Rate(0) => a.label("清除评分", "Clear rating"),
            Action::Rate(n) if a.english() => {
                return if n == 1 {
                    "1 star".into()
                } else {
                    format!("{n} stars")
                };
            }
            Action::Rate(n) => return format!("{n} 星"),
            Action::Reload => a.label("重新读取", "Reload"),
            Action::Filter => {
                return match self.filter.rating {
                    PhotoRatingFilter::AtLeast(n) if a.english() => format!("Rating ≥ {n}"),
                    PhotoRatingFilter::AtLeast(n) => format!("{n} 星及以上"),
                    PhotoRatingFilter::Unrated => a.label("未评分", "Unrated").into(),
                    _ => a.label("全部评分", "All ratings").into(),
                };
            }
            Action::Color => {
                return match self.filter.color {
                    PhotoColorFilter::Any => a.label("全部色标", "All labels").into(),
                    PhotoColorFilter::Unlabelled => a.label("无色标", "No label").into(),
                    PhotoColorFilter::Label(label) => color(a, label),
                };
            }
            Action::Rejects => {
                if self.filter.hide_rejected {
                    a.label("排除弃片", "Skip rejected")
                } else {
                    a.label("含弃片", "Include rejected")
                }
            }
            Action::Pick => a.label("复制筛选结果…", "Copy matches…"),
            Action::Commit => a.label("确认新建副本", "Confirm new copies"),
            Action::Retry => a.label("核对剩余照片… R", "Review remaining… R"),
            Action::Results => a.label("查看上次复制结果", "View last copy results"),
            Action::Back => a.label("返回挑片", "Back to comparison"),
            Action::Cancel => a.label("取消复制", "Cancel copy"),
            Action::Page(false) => a.label("上一页", "Previous page"),
            Action::Page(true) => a.label("下一页", "Next page"),
            Action::Restore => a.label("恢复快捷键", "Restore shortcut"),
            Action::Unbind => a.label("撤销快捷键恢复", "Remove shortcut"),
        }
        .into()
    }

    fn images(&self, a: Appearance, t: ThemeTokens) -> Div {
        let [pinned, candidate] = self.views.frames(&self.album);
        let active_side = self.views.active();
        let canvas_bg = t.bg;
        let pane_body = |id: &'static str,
                         aria: String,
                         Frame { pan, zoom }: Frame,
                         image: Option<std::sync::Arc<gpui::RenderImage>>| {
            let missing = image.is_none();
            div()
                .id(id)
                .role(Role::Image)
                .accessibility_id(id)
                .aria_label(aria)
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .bg(canvas_bg)
                .when_some(image, |el, frame| {
                    el.child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, (), window, _| {
                                let source = frame.size(0);
                                let pane = [bounds.size.width, bounds.size.height].map(f32::from);
                                let pixels = [source.width.0 as f32, source.height.0 as f32];
                                let Some(([x, y], [w, h])) = pan.layout(pane, pixels, zoom) else {
                                    return;
                                };
                                let rect = Bounds {
                                    origin: bounds.origin + point(px(x), px(y)),
                                    size: size(px(w), px(h)),
                                };
                                let _ = window.paint_image(
                                    bounds,
                                    rect,
                                    Default::default(),
                                    frame,
                                    0,
                                    false,
                                );
                            },
                        )
                        .size_full(),
                    )
                })
                .when(missing, |el| {
                    el.flex()
                        .items_center()
                        .justify_center()
                        .child(icons::render(Glyph::Photo, IconSize::Lg, t.text_faint, t))
                })
        };

        let left_title = file_title(self.album.left().path());
        let right_title = file_title(self.album.right().path());
        let left_aria = format!("{} · {left_title}", a.label("锁定", "Pinned"));
        let mut right_aria = format!("{} · {right_title}", a.label("右图", "Right"));
        let marks_value = self.marks.map(|s| s.value());
        if let Some(marks) = marks_value {
            right_aria.push_str(&format!(" · {} / 5", marks.rating()));
            if let Some(label) = marks.color() {
                right_aria.push_str(&format!(" · {}", color(a, label)));
            }
            if marks.rejected() {
                right_aria.push_str(a.label(" · 弃片", " · Rejected"));
            }
        }

        let left_active = active_side == Some(Side::Left);
        let right_active = active_side == Some(Side::Right);
        let left_zoom_label = format!("{:.0}%", pinned.zoom * 100.);
        let right_zoom_label = format!("{:.0}%", candidate.zoom * 100.);

        let left_header = div()
            .w_full()
            .min_h(t.row_h)
            .flex_none()
            .px(t.sp_2)
            .py(px(3.))
            .bg(t.surface)
            .border_b_1()
            .border_color(t.line)
            .flex()
            .items_center()
            .justify_between()
            .gap(t.sp_2)
            .child(
                hstack(6.)
                    .flex_1()
                    .min_w_0()
                    .child(
                        hstack(4.)
                            .flex_none()
                            .px(px(6.))
                            .py(px(1.))
                            .rounded(t.r_sm)
                            .bg(if left_active {
                                t.accent_tint
                            } else {
                                t.badge_bg
                            })
                            .border_1()
                            .border_color(if left_active { t.accent } else { t.line_strong })
                            .text_size(t.text_xs)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if left_active { t.accent } else { t.text_muted })
                            .whitespace_nowrap()
                            .child(icons::render(
                                Glyph::PinFill,
                                IconSize::Sm,
                                if left_active { t.accent } else { t.text_dim },
                                t,
                            ))
                            .child(format!("A · {}", a.label("锁定", "Pinned"))),
                    )
                    .child(
                        ellipsis_text(left_title)
                            .flex_1()
                            .text_size(t.text_sm)
                            .text_color(t.text),
                    ),
            )
            .child(badge(
                left_zoom_label,
                if left_active || pinned.zoom > 1. {
                    BadgeTone::Accent
                } else {
                    BadgeTone::Neutral
                },
                t,
            ));

        let mut right_badges = hstack(4.).flex_none();
        if let Some(marks) = marks_value {
            let rating = marks.rating();
            right_badges = right_badges.child(
                hstack(3.)
                    .flex_none()
                    .px(px(5.))
                    .py(px(1.))
                    .rounded(t.r_sm)
                    .bg(t.bg)
                    .border_1()
                    .border_color(if rating > 0 { t.line_strong } else { t.line })
                    .font_family(t.font_mono)
                    .text_size(t.text_xs)
                    .text_color(if rating > 0 { t.text } else { t.text_faint })
                    .whitespace_nowrap()
                    .child(icons::render(
                        if rating > 0 {
                            Glyph::StarFill
                        } else {
                            Glyph::Star
                        },
                        IconSize::Sm,
                        if rating > 0 {
                            star_color(t)
                        } else {
                            t.text_faint
                        },
                        t,
                    ))
                    .child(format!("{rating}/5")),
            );
            if let Some(label) = marks.color() {
                right_badges = right_badges.child(
                    hstack(4.)
                        .flex_none()
                        .px(px(5.))
                        .py(px(1.))
                        .rounded(t.r_sm)
                        .bg(t.bg)
                        .border_1()
                        .border_color(t.line_strong)
                        .text_size(t.text_xs)
                        .text_color(t.text_muted)
                        .whitespace_nowrap()
                        .child(color_dot(color_swatch_hex(label), 7., t))
                        .child(color_short(a, label)),
                );
            }
            if marks.rejected() {
                right_badges = right_badges.child(
                    hstack(3.)
                        .flex_none()
                        .px(px(5.))
                        .py(px(1.))
                        .rounded(t.r_sm)
                        .bg(t.danger_tint)
                        .border_1()
                        .border_color(t.danger)
                        .text_size(t.text_xs)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.danger)
                        .whitespace_nowrap()
                        .child(icons::render(Glyph::Close, IconSize::Sm, t.danger, t))
                        .child(a.label("弃片", "Rejected")),
                );
            }
        }
        right_badges = right_badges.child(badge(
            right_zoom_label,
            if right_active || candidate.zoom > 1. {
                BadgeTone::Accent
            } else {
                BadgeTone::Neutral
            },
            t,
        ));

        let right_header = div()
            .w_full()
            .min_h(t.row_h)
            .flex_none()
            .px(t.sp_2)
            .py(px(3.))
            .bg(t.surface)
            .border_b_1()
            .border_color(t.line)
            .flex()
            .items_center()
            .justify_between()
            .gap(t.sp_2)
            .child(
                hstack(6.)
                    .flex_1()
                    .min_w_0()
                    .child(
                        hstack(4.)
                            .flex_none()
                            .px(px(6.))
                            .py(px(1.))
                            .rounded(t.r_sm)
                            .bg(t.accent_tint)
                            .border_1()
                            .border_color(t.accent)
                            .text_size(t.text_xs)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.accent)
                            .whitespace_nowrap()
                            .child(format!("B · {}", a.label("右图", "Right"))),
                    )
                    .child(
                        ellipsis_text(right_title)
                            .flex_1()
                            .text_size(t.text_sm)
                            .text_color(t.text),
                    ),
            )
            .child(right_badges);

        let left_pane = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .rounded(t.r_md)
            .overflow_hidden()
            .bg(t.surface)
            .border_1()
            .border_color(if left_active { t.accent } else { t.line_strong })
            .child(left_header)
            .child(pane_body(
                "photo-compare-left",
                left_aria,
                pinned,
                Some(self.left.clone()),
            ));

        let right_pane = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .rounded(t.r_md)
            .overflow_hidden()
            .bg(t.surface)
            .border_1()
            .border_color(if right_active {
                t.accent
            } else {
                t.line_strong
            })
            .child(right_header)
            .child(pane_body(
                "photo-compare-right",
                right_aria,
                candidate,
                self.image.clone(),
            ));

        div()
            .flex()
            .flex_1()
            .min_h(px(120.))
            .w_full()
            .p(t.sp_2)
            .gap(t.sp_2)
            .child(left_pane)
            .child(right_pane)
    }
}

fn pages(actions: &mut Vec<Action>, page: usize, count: usize) {
    if page > 0 {
        actions.push(Action::Page(false));
    }
    if (page + 1) * PAGE < count {
        actions.push(Action::Page(true));
    }
}

fn result_controls(page: usize, count: usize) -> Vec<Action> {
    let mut actions = vec![Action::Back, Action::Close];
    pages(&mut actions, page, count);
    actions
}

fn files(
    dialog: gpui::Stateful<Div>,
    a: Appearance,
    page: usize,
    title: &'static str,
    kind: &'static str,
    names: impl ExactSizeIterator<Item = String>,
) -> gpui::Stateful<Div> {
    let t = a.tokens();
    let total_items = names.len();
    let count = total_items.div_ceil(PAGE).max(1);
    let heading = format!("{title} · {} / {count}", page + 1);
    let is_result = kind == "result";
    let items: Vec<String> = names.skip(page * PAGE).take(PAGE).collect();
    let item_count = items.len();

    let header = div()
        .w_full()
        .min_h(px(38.))
        .flex_none()
        .px(t.sp_3)
        .py(t.sp_2)
        .bg(t.bg)
        .border_b_1()
        .border_color(t.line)
        .flex()
        .items_center()
        .justify_between()
        .gap(t.sp_2)
        .child(
            hstack(8.)
                .flex_1()
                .min_w_0()
                .child(div().flex_none().size(px(6.)).bg(t.accent))
                .child(
                    ellipsis_text(title)
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(t.text_lg)
                        .text_color(t.text),
                ),
        )
        .child(
            div()
                .id("copy-page")
                .role(Role::Status)
                .accessibility_id("photo-compare-copy-page")
                .a11y_synthetic_children(|tree| {
                    tree.parent_node().set_live(accesskit::Live::Polite)
                })
                .aria_label(heading.clone())
                .flex_none()
                .px(px(7.))
                .py(px(2.))
                .rounded(t.r_sm)
                .bg(t.badge_bg)
                .border_1()
                .border_color(t.line_strong)
                .font_family(t.font_mono)
                .text_size(t.text_xs)
                .text_color(t.text_muted)
                .whitespace_nowrap()
                .child(heading),
        );

    let rows = div()
        .w_full()
        .flex()
        .flex_col()
        .children(items.into_iter().enumerate().map(|(index, name)| {
            let ordinal = page * PAGE + index + 1;
            let last = index + 1 == item_count;
            let row = div()
                .id(("copy-file", index))
                .role(Role::Document)
                .accessibility_id(format!("photo-compare-{kind}-{}", page * PAGE + index))
                .aria_label(name.clone())
                .w_full()
                .min_h(t.row_h)
                .px(t.sp_3)
                .py(px(5.))
                .when(!last, |el| el.border_b_1().border_color(t.line))
                .flex()
                .items_center()
                .justify_between()
                .gap(t.sp_2);

            if is_result && let Some((status_text, file_part)) = name.split_once(" · ") {
                let (tone, icon_glyph) = match status_text {
                    "在此停止" | "Stopped here" => (BadgeTone::Danger, Some(Glyph::Close)),
                    "未开始" | "Not started" => (BadgeTone::Muted, None),
                    _ => (BadgeTone::Neutral, Some(Glyph::Check)),
                };
                let (pill_bg, pill_border, pill_fg) = match tone {
                    BadgeTone::Danger => (t.danger_tint, t.danger, t.danger),
                    BadgeTone::Muted => (t.bg, t.line, t.text_faint),
                    _ => (t.badge_bg, t.line_strong, t.text_muted),
                };
                row.child(
                    hstack(8.)
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .flex_none()
                                .min_w(px(26.))
                                .font_family(t.font_mono)
                                .text_size(t.text_xs)
                                .text_color(t.text_faint)
                                .child(format!("{ordinal:02}")),
                        )
                        .child(
                            hstack(4.)
                                .flex_none()
                                .px(px(6.))
                                .py(px(1.))
                                .rounded(t.r_sm)
                                .bg(pill_bg)
                                .border_1()
                                .border_color(pill_border)
                                .text_size(t.text_xs)
                                .text_color(pill_fg)
                                .whitespace_nowrap()
                                .when_some(icon_glyph, |el, g| {
                                    el.child(icons::render(g, IconSize::Sm, pill_fg, t))
                                })
                                .child(status_text.to_owned()),
                        )
                        .child(render_file_mapping(file_part, a, t)),
                )
            } else {
                row.child(
                    hstack(8.)
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .flex_none()
                                .min_w(px(26.))
                                .font_family(t.font_mono)
                                .text_size(t.text_xs)
                                .text_color(t.text_faint)
                                .child(format!("{ordinal:02}")),
                        )
                        .child(render_file_mapping(&name, a, t)),
                )
            }
        }));

    let card = div()
        .w_full()
        .max_w(px(740.))
        .mx_auto()
        .rounded(t.r_md)
        .bg(t.surface)
        .border_1()
        .border_color(t.line_strong)
        .shadow(t.popover_shadow())
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(header)
        .child(rows);

    dialog.child(
        div()
            .id("copy-files-body")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .p(t.sp_3)
            .flex()
            .flex_col()
            .child(card),
    )
}

fn render_file_mapping(mapping: &str, a: Appearance, t: ThemeTokens) -> Div {
    if let Some((src, dst)) = mapping.split_once(" → ") {
        hstack(6.)
            .flex_1()
            .min_w_0()
            .child(
                ellipsis_text(src.to_owned())
                    .font_family(t.font_mono)
                    .text_size(t.text_sm)
                    .text_color(t.text_dim),
            )
            .child(
                div()
                    .flex_none()
                    .font_family(t.font_mono)
                    .text_size(t.text_sm)
                    .text_color(t.accent)
                    .child("→"),
            )
            .child(
                ellipsis_text(dst.to_owned())
                    .flex_1()
                    .font_family(t.font_mono)
                    .text_size(t.text_sm)
                    .text_color(t.text),
            )
            .child(badge(a.label("重命名", "Renamed"), BadgeTone::Accent, t))
    } else {
        ellipsis_text(mapping.to_owned())
            .flex_1()
            .font_family(t.font_mono)
            .text_size(t.text_sm)
            .text_color(t.text)
    }
}

fn starts_control_group(action: Action, previous: Option<Action>) -> bool {
    let Some(prev) = previous else {
        return false;
    };
    let group = |a: Action| match a {
        Action::Close | Action::Cancel | Action::Back | Action::Results => 0,
        Action::Step(_) | Action::Page(_) => 1,
        Action::Zoom(_) | Action::Link | Action::SwitchPane | Action::Fit | Action::Pan(_) => 2,
        Action::Reload => 3,
        Action::Rate(_) => 4,
        Action::Replay(_) => 5,
        Action::Filter | Action::Color | Action::Rejects => 6,
        Action::Pick | Action::Commit | Action::Retry => 7,
        Action::Restore | Action::Unbind => 8,
    };
    group(action) != group(prev)
}

impl Desktop {
    pub(super) fn mount_culling(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use Action::*;
        let restored = self.culling_status(cx) == Status::Restored;
        let Some(panel) = self.culling.panel.as_mut() else {
            return;
        };
        let mut actions = vec![Close];
        if let Some(receipt) = panel.visible_receipt() {
            actions = result_controls(panel.page, receipt.count());
        } else if let Some(plan) = &panel.plan {
            actions.insert(0, Cancel);
            pages(&mut actions, panel.page, plan.names().len());
            actions.push(Commit);
        } else if panel.retry.is_some() {
            // A conflict never focuses a write or reuses the previous
            // confirmation. Escape returns to the full selection.
            actions.insert(0, Cancel);
            actions.push(Retry);
        } else if panel.pending.is_none() {
            if panel.album.photos().len() > 2 {
                actions.extend([Step(false), Step(true)]);
            }
            actions.extend([Zoom(false), Zoom(true), Link]);
            if panel.views.active().is_some() {
                actions.push(SwitchPane);
            }
            if panel.album.zoom() > 1. {
                actions.push(Fit);
                actions.extend(
                    [
                        Direction::Left,
                        Direction::Right,
                        Direction::Up,
                        Direction::Down,
                    ]
                    .map(Pan),
                );
            }
            actions.push(Reload);
            if panel.marks.is_some() {
                actions.extend((0..=5).map(Rate));
            }
            if panel.can_mark {
                if let Some(record) = &panel.last_rating {
                    actions.push(Replay(record.redo));
                }
                actions.extend([Filter, Color, Rejects, Pick]);
            }
            if panel.review.is_some() {
                actions.push(Restore);
            }
            if restored {
                actions.push(Unbind);
            }
        }
        if panel.receipt.is_some()
            && !panel.reading_receipt
            && panel.plan.is_none()
            && panel.pending.is_none()
        {
            // One Tab from Close (or Cancel after a partial copy).
            actions.insert(1, Results);
        }
        let prior = panel
            .controls
            .0
            .iter()
            .find(|(_, handle)| handle.is_focused(window))
            .and_then(|(key, _)| key.resume_focus(panel.views.active(), panel.album.zoom()));
        // The temporary close-only controls retire stale clicks while the worker
        // runs. Restore navigation focus afterwards, never focus a write.
        let prior = if panel.pending.is_some() {
            panel.resume_focus = prior;
            None
        } else {
            prior.or(panel.resume_focus.take())
        };
        panel.controls = Controls::new(actions, cx);
        let selected = panel
            .controls
            .0
            .iter()
            .position(|(key, _)| Some(*key) == prior)
            .unwrap_or(0);
        panel.controls.1.scroll_to_item(selected);
        window.focus(&panel.controls.0[selected].1, cx);
        cx.notify();
    }

    fn culling_action(
        &mut self,
        mount: &Rc<Controls>,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use Action::*;
        if !self
            .culling
            .panel
            .as_ref()
            .is_some_and(|p| Rc::ptr_eq(mount, &p.controls))
            || !mount.contains(action)
        {
            return;
        }
        if action == Close {
            self.close_culling(window, cx);
            return;
        }
        if !self.culling_live(cx) {
            self.revoke_culling(window, cx);
            return;
        }
        if !window.is_window_active() || !window.is_visible() {
            return;
        }
        let panel = self.culling.panel.as_mut().expect("visible controls");
        match action {
            Close => return,
            Step(next) => {
                if panel.album.step(next) {
                    self.load_candidate(window, cx);
                }
                return;
            }
            Link => panel.views.toggle_link(&panel.album),
            SwitchPane => panel.views.switch_side(&mut panel.album),
            Zoom(increase) => {
                let was_fit = panel.album.zoom() == 1.;
                panel.album.magnify(increase);
                panel.views.pan.constrain(panel.album.zoom());
                if was_fit == (panel.album.zoom() == 1.) {
                    cx.notify();
                    return;
                }
            }
            Pan(direction) => {
                panel.views.pan.step(direction, panel.album.zoom());
                cx.notify();
                return;
            }
            Fit => panel.views.fit(&mut panel.album),
            Filter => {
                panel.filter.rating = match panel.filter.rating {
                    PhotoRatingFilter::AtLeast(n) if n < 5 => PhotoRatingFilter::AtLeast(n + 1),
                    PhotoRatingFilter::AtLeast(_) => PhotoRatingFilter::Unrated,
                    PhotoRatingFilter::Unrated => PhotoRatingFilter::Any,
                    _ => PhotoRatingFilter::AtLeast(1),
                }
            }
            Color => panel.filter.color = next_color(panel.filter.color),
            Rejects => panel.filter.hide_rejected = !panel.filter.hide_rejected,
            Results | Back => {
                panel.reading_receipt = action == Results;
                panel.page = 0;
            }
            Cancel => {
                panel.plan = None;
                panel.retry = None;
                panel.status = "已取消复制。此前完成的副本会保留。".into();
            }
            Page(next) => {
                if next {
                    panel.page += 1;
                } else {
                    panel.page = panel.page.saturating_sub(1);
                }
            }
            Restore | Unbind => {
                let Some(selected) = self.culling.selected.as_ref() else {
                    return;
                };
                let owner = selected.entry.owner();
                if action == Unbind {
                    self.culling.bindings.revoke(owner);
                } else if let Some(review) = panel.review.take()
                    && self
                        .culling
                        .bindings
                        .confirm(&self.keymap, review, owner)
                        .is_err()
                {
                    panel.status = "快捷键或授权已改变，请重新确认。".into();
                }
                panel.review = self
                    .culling
                    .bindings
                    .review(&self.keymap, COMPARE, Content::Image, owner)
                    .ok();
            }
            Reload | Rate(_) | Replay(_) | Pick | Retry | Commit => {
                self.culling_work(action, window, cx);
                return;
            }
        }
        self.mount_culling(window, cx);
    }

    pub(in crate::ui) fn culling_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = self.culling.panel.as_ref() else {
            return;
        };
        let controls = panel.controls.clone();
        let key = &event.keystroke;
        let mods = key.modifiers;
        let mut command = mods;
        command.shift = false;
        if command == gpui::Modifiers::secondary_key(cx) && key.key == "z" && !event.is_held {
            self.culling_action(&controls, Action::Replay(mods.shift), window, cx);
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if mods.platform || mods.alt || mods.control {
            return;
        }
        match key.key.as_str() {
            "tab" | "f6" => controls.focus(mods.shift, window, cx),
            "escape" if !event.is_held => {
                let action = if panel.reading_receipt {
                    Action::Back
                } else if panel.plan.is_some() || panel.retry.is_some() {
                    Action::Cancel
                } else {
                    Action::Close
                };
                self.culling_action(&controls, action, window, cx);
            }
            "r" if controls.contains(Action::Retry) && !mods.shift && !event.is_held => {
                self.culling_action(&controls, Action::Retry, window, cx);
            }
            "home" if !mods.shift && !event.is_held => {
                self.culling_action(&controls, Action::Fit, window, cx);
            }
            "left" | "right" | "up" | "down" if mods.shift => {
                let direction = match key.key.as_str() {
                    "left" => Direction::Left,
                    "right" => Direction::Right,
                    "up" => Direction::Up,
                    _ => Direction::Down,
                };
                self.culling_action(&controls, Action::Pan(direction), window, cx);
            }
            "left" | "right" if !event.is_held && !mods.shift => {
                let next = key.key == "right";
                let action = if panel.plan.is_some() || panel.reading_receipt {
                    Action::Page(next)
                } else {
                    Action::Step(next)
                };
                self.culling_action(&controls, action, window, cx);
            }
            "-" | "=" | "+" => {
                self.culling_action(&controls, Action::Zoom(key.key != "-"), window, cx)
            }
            "0" | "1" | "2" | "3" | "4" | "5" if !event.is_held && !mods.shift => {
                self.culling_action(
                    &controls,
                    Action::Rate(key.key.as_bytes()[0] - b'0'),
                    window,
                    cx,
                );
            }
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    pub(in crate::ui) fn culling_overlay(&self, cx: &Context<Self>) -> Option<Div> {
        let panel = self.culling.panel.as_ref()?;
        let live = self.culling_live(cx);
        // Host-owned confirmation & culling workspace always uses host appearance.
        let a = self.appearance;
        let t = a.tokens();
        let mut dialog = div()
            .id(&panel.controls.0[0].1)
            .role(Role::Dialog)
            .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
            .accessibility_id("photo-compare")
            .aria_label(a.label("并排比较照片", "Compare photos"))
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(t.bg)
            .text_color(t.text)
            .text_size(t.text_md)
            .font_family(t.font_ui)
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_scroll(|_, _, cx| cx.stop_propagation());
        if !live {
            dialog = dialog.child(
                div()
                    .flex_1()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(t.sp_4)
                    .child(kit::empty_state_card(
                        Some(Glyph::Info),
                        a.label("照片或授权已更改。", "Photo or permissions changed."),
                        None,
                        Vec::new(),
                        t,
                    )),
            );
        } else if let Some(receipt) = panel.visible_receipt() {
            let title = a.label("上次复制结果", "Last copy results");
            dialog = files(
                dialog.aria_label(title),
                a,
                panel.page,
                title,
                "result",
                receipt.names(a.english()),
            );
        } else if let Some(plan) = &panel.plan {
            dialog = files(
                dialog,
                a,
                panel.page,
                a.label("复制前确认", "Review copies"),
                "output",
                plan.names(),
            );
        } else {
            let keys = self.keymap.recorded(COMPARE, Content::Image).join("、");
            let culling_status = self.culling_status(cx);
            let state = match culling_status {
                Status::Conflict => format!(
                    "{} · {keys}",
                    a.label("快捷键冲突，请先修改绑定", "Resolve shortcut conflict")
                ),
                Status::AwaitingConfirmation => {
                    format!("{} · {keys}", a.label("待恢复", "Awaiting confirmation"))
                }
                Status::Restored => format!("{} · {keys}", a.label("已恢复", "Restored")),
                _ => a.label("未绑定快捷键", "No shortcut").to_owned(),
            };
            let zoom = panel.album.zoom();
            let [left_frame, right_frame] = panel.views.frames(&panel.album);
            let mut info = if let Some(side) = panel.views.active() {
                let target = match side {
                    Side::Left => a.label("正在调整左图", "Adjusting left"),
                    Side::Right => a.label("正在调整右图", "Adjusting right"),
                };
                format!(
                    "{target} · {} {:.0}% · {} {:.0}% · {state}",
                    a.label("左图", "Left"),
                    left_frame.zoom * 100.,
                    a.label("右图", "Right"),
                    right_frame.zoom * 100.,
                )
            } else {
                format!(
                    "{} {:.0}% · {state}",
                    a.label("并排比较 · 同步缩放", "Compare · Linked zoom"),
                    zoom * 100.
                )
            };
            if panel.views.active() == Some(Side::Left) && panel.marks.is_some() {
                info.push_str(
                    a.label(" · 数字键给右图评分", " · Number keys rate the right photo"),
                );
            }
            if zoom > 1. {
                let [x, y] = panel.views.pan.center().map(|n| n * 100.);
                let hint = a.label(
                    "Shift + 方向键平移，Home 复位",
                    "Shift + arrows to pan, Home to fit",
                );
                info.push_str(&format!(" · {x:.0}% × {y:.0}% · {hint}"));
            }

            let link_active = panel.views.active().is_none();
            let mut left_cluster = hstack(8.)
                .flex_wrap()
                .child(
                    hstack(6.)
                        .flex_none()
                        .child(div().flex_none().size(px(6.)).bg(t.accent))
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .text_size(t.text_md)
                                .text_color(t.text)
                                .whitespace_nowrap()
                                .child(a.label("双图挑片", "Photo Culling")),
                        ),
                )
                .child(
                    hstack(4.)
                        .flex_none()
                        .px(px(6.))
                        .py(px(1.))
                        .rounded(t.r_sm)
                        .bg(if link_active {
                            t.badge_bg
                        } else {
                            t.accent_tint
                        })
                        .border_1()
                        .border_color(if link_active { t.line_strong } else { t.accent })
                        .text_size(t.text_xs)
                        .text_color(if link_active { t.text_muted } else { t.accent })
                        .whitespace_nowrap()
                        .child(icons::render(
                            Glyph::Link,
                            IconSize::Sm,
                            if link_active { t.text_dim } else { t.accent },
                            t,
                        ))
                        .child(match panel.views.active() {
                            None => a.label("同步缩放", "Linked zoom"),
                            Some(Side::Left) => a.label("独立 · 左图", "Independent · Left"),
                            Some(Side::Right) => a.label("独立 · 右图", "Independent · Right"),
                        }),
                );

            if let Some(side) = panel.views.active() {
                left_cluster = left_cluster
                    .child(badge(
                        format!("A {:.0}%", left_frame.zoom * 100.),
                        if side == Side::Left {
                            BadgeTone::Accent
                        } else {
                            BadgeTone::Neutral
                        },
                        t,
                    ))
                    .child(badge(
                        format!("B {:.0}%", right_frame.zoom * 100.),
                        if side == Side::Right {
                            BadgeTone::Accent
                        } else {
                            BadgeTone::Neutral
                        },
                        t,
                    ));
            } else {
                left_cluster = left_cluster.child(badge(
                    format!("{:.0}%", zoom * 100.),
                    if zoom > 1. {
                        BadgeTone::Accent
                    } else {
                        BadgeTone::Neutral
                    },
                    t,
                ));
            }

            if zoom > 1. {
                let [x, y] = panel.views.pan.center().map(|n| n * 100.);
                left_cluster = left_cluster
                    .child(badge(format!("{x:.0}% × {y:.0}%"), BadgeTone::Muted, t))
                    .child(
                        hstack(4.)
                            .flex_none()
                            .child(keycap("⇧↑↓←→", t))
                            .child(keycap("Home", t)),
                    );
            }

            let status_tone = match culling_status {
                Status::Conflict => BadgeTone::Danger,
                Status::AwaitingConfirmation => BadgeTone::Accent,
                Status::Restored => BadgeTone::Neutral,
                _ => BadgeTone::Muted,
            };
            let mut right_cluster = hstack(6.).flex_wrap();
            if panel.views.active() == Some(Side::Left) && panel.marks.is_some() {
                right_cluster = right_cluster.child(badge(
                    a.label("0–5 给右图评分", "0–5 rates right"),
                    BadgeTone::Accent,
                    t,
                ));
            }
            right_cluster = right_cluster.child(badge(state, status_tone, t));

            let view_bar = div()
                .id("comparison-view")
                .role(Role::Status)
                .accessibility_id("photo-compare-view")
                .a11y_synthetic_children(|tree| {
                    tree.parent_node().set_live(accesskit::Live::Polite)
                })
                .aria_label(info)
                .w_full()
                .flex_none()
                .px(t.sp_3)
                .py(px(6.))
                .bg(t.surface)
                .border_b_1()
                .border_color(t.line)
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(t.sp_2)
                .child(left_cluster)
                .child(right_cluster);

            dialog = dialog.child(view_bar).child(panel.images(a, t));
        }

        if live {
            let status = panel.visible_receipt().map_or_else(
                || panel.status.clone(),
                |receipt| receipt.summary(a.english()),
            );
            let dot_color = if panel.retry.is_some() {
                t.danger
            } else if panel.plan.is_some() || panel.pending.is_some() {
                t.accent
            } else if status.is_empty() {
                t.text_faint
            } else {
                t.text_dim
            };
            let text_color = if panel.retry.is_some() {
                t.danger
            } else {
                t.text_muted
            };
            dialog = dialog.child(
                div()
                    .id("comparison-status")
                    .role(Role::Status)
                    .accessibility_id("photo-compare-status")
                    .aria_label(status.clone())
                    .w_full()
                    .min_h(t.row_h)
                    .flex_none()
                    .px(t.sp_3)
                    .py(px(6.))
                    .bg(t.surface)
                    .border_t_1()
                    .border_color(t.line)
                    .flex()
                    .items_center()
                    .gap(t.sp_2)
                    .when(!status.is_empty(), |el| {
                        el.child(div().flex_none().size(px(6.)).bg(dot_color))
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(t.text_sm)
                            .text_color(text_color)
                            .child(status),
                    ),
            );
        }

        // Preserve exact 1-to-1 direct children for `panel.controls.1.scroll_to_item(index)`.
        let mut buttons = div()
            .id("comparison-toolbar")
            .track_scroll(&panel.controls.1)
            .overflow_y_scroll()
            .max_h(relative(0.36))
            .w_full()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .px(t.sp_3)
            .py(t.sp_2)
            .gap(px(5.))
            .bg(t.bg)
            .border_t_1()
            .border_color(t.line);
        let mut prev_action = None;
        let current_rating = panel.marks.map(|m| m.value().rating());
        for (action, handle) in &panel.controls.0 {
            let action = *action;
            if !live && action != Action::Close {
                continue;
            }
            let group_gap = starts_control_group(action, prev_action);
            prev_action = Some(action);
            let mut caption = panel.caption(action, a);
            let active = panel.views.active();
            if active.is_some() && matches!(action, Action::Step(_) | Action::Rate(_)) {
                caption = format!("{} · {caption}", a.label("右图", "Right"));
            }
            let mount = panel.controls.clone();
            let base = command_button(
                action.id(),
                caption.clone(),
                handle,
                cx,
                move |view, window, cx| {
                    view.culling_action(&mount, action, window, cx);
                },
            )
            .when(group_gap, |el| el.ml(px(6.)))
            .when_some(
                active.filter(|_| matches!(action, Action::Zoom(_) | Action::Pan(_))),
                |el, side| {
                    el.aria_description(match side {
                        Side::Left => a.label("只调整左图", "Left photo only"),
                        Side::Right => a.label("只调整右图", "Right photo only"),
                    })
                },
            )
            .when(
                matches!(action, Action::Rate(n) if current_rating == Some(n)),
                |el| el.aria_description(a.label("当前值", "Current")),
            )
            .max_w_full();

            let (variant, selected, accent_sel) = match action {
                Action::Commit => (ButtonVariant::Primary, false, false),
                Action::Link => (ButtonVariant::Chip, active.is_none(), true),
                Action::SwitchPane => (ButtonVariant::Chip, true, true),
                Action::Rate(n) => (ButtonVariant::Chip, current_rating == Some(n), true),
                Action::Filter => (
                    ButtonVariant::Chip,
                    panel.filter.rating != PhotoRatingFilter::Any,
                    true,
                ),
                Action::Color => (
                    ButtonVariant::Chip,
                    panel.filter.color != PhotoColorFilter::Any,
                    true,
                ),
                Action::Rejects => (ButtonVariant::Chip, panel.filter.hide_rejected, true),
                Action::Pick | Action::Retry => (ButtonVariant::Chip, true, true),
                _ => (ButtonVariant::Secondary, false, false),
            };

            let styled = kit::style_button(
                base,
                ButtonStyle::new(variant, ButtonSize::Sm)
                    .selected(selected)
                    .accent_when_selected(accent_sel),
                t,
            );

            let button = match action {
                Action::Close | Action::Cancel => styled
                    .child(icons::render(Glyph::Close, IconSize::Sm, t.text_dim, t))
                    .child(ellipsis_text(caption)),
                Action::Back | Action::Step(false) | Action::Page(false) => styled
                    .child(icons::render(Glyph::Prev, IconSize::Sm, t.text_dim, t))
                    .child(ellipsis_text(caption)),
                Action::Step(true) | Action::Page(true) => styled
                    .child(ellipsis_text(caption))
                    .child(icons::render(Glyph::Next, IconSize::Sm, t.text_dim, t)),
                Action::Zoom(false) => styled
                    .child(icons::render(Glyph::Minus, IconSize::Sm, t.text_dim, t))
                    .child(ellipsis_text(caption)),
                Action::Zoom(true) => styled
                    .child(icons::render(Glyph::Plus, IconSize::Sm, t.text_dim, t))
                    .child(ellipsis_text(caption)),
                Action::Link => styled
                    .child(icons::render(
                        Glyph::Link,
                        IconSize::Sm,
                        if selected { t.accent } else { t.text_dim },
                        t,
                    ))
                    .child(ellipsis_text(caption)),
                Action::SwitchPane => styled
                    .child(icons::render(
                        match active {
                            Some(Side::Left) => Glyph::PanelRight,
                            _ => Glyph::PanelLeft,
                        },
                        IconSize::Sm,
                        t.accent,
                        t,
                    ))
                    .child(ellipsis_text(caption)),
                Action::Fit => styled
                    .child(icons::render(Glyph::Fit, IconSize::Sm, t.text_dim, t))
                    .child(ellipsis_text(caption)),
                Action::Pan(dir) => styled.font_family(t.font_mono).px(px(8.)).child(match dir {
                    Direction::Left => "←",
                    Direction::Right => "→",
                    Direction::Up => "↑",
                    Direction::Down => "↓",
                }),
                Action::Reload => styled
                    .child(icons::render(Glyph::Refresh, IconSize::Sm, t.text_dim, t))
                    .child(ellipsis_text(caption)),
                Action::Rate(0) => styled
                    .child(icons::render(
                        Glyph::Close,
                        IconSize::Sm,
                        if selected { t.accent } else { t.text_dim },
                        t,
                    ))
                    .child(ellipsis_text(caption)),
                Action::Rate(n) => {
                    let filled = current_rating.is_some_and(|r| r >= n);
                    let glyph = if filled { Glyph::StarFill } else { Glyph::Star };
                    let color = if filled { star_color(t) } else { t.text_dim };
                    styled
                        .child(icons::render(glyph, IconSize::Sm, color, t))
                        .child(ellipsis_text(caption))
                }
                Action::Replay(_) => styled
                    .child(icons::render(Glyph::Restore, IconSize::Sm, t.text_dim, t))
                    .child(ellipsis_text(caption)),
                Action::Filter => styled
                    .child(icons::render(
                        if selected {
                            Glyph::StarFill
                        } else {
                            Glyph::Star
                        },
                        IconSize::Sm,
                        if selected { star_color(t) } else { t.text_dim },
                        t,
                    ))
                    .child(ellipsis_text(caption)),
                Action::Color => styled
                    .when_some(
                        match panel.filter.color {
                            PhotoColorFilter::Label(label) => Some(label),
                            _ => None,
                        },
                        |el, label| el.child(color_dot(color_swatch_hex(label), 8., t)),
                    )
                    .child(ellipsis_text(caption)),
                Action::Rejects => styled
                    .child(icons::render(
                        Glyph::Close,
                        IconSize::Sm,
                        if selected { t.danger } else { t.text_dim },
                        t,
                    ))
                    .child(ellipsis_text(caption)),
                Action::Pick => styled
                    .child(icons::render(Glyph::CopyImage, IconSize::Sm, t.accent, t))
                    .child(ellipsis_text(caption)),
                Action::Retry => styled
                    .child(icons::render(Glyph::Refresh, IconSize::Sm, t.accent, t))
                    .child(ellipsis_text(caption)),
                Action::Commit => styled
                    .child(icons::render(Glyph::Check, IconSize::Sm, t.on_accent, t))
                    .child(ellipsis_text(caption)),
                Action::Results => styled
                    .child(icons::render(Glyph::Info, IconSize::Sm, t.text_dim, t))
                    .child(ellipsis_text(caption)),
                Action::Restore | Action::Unbind => styled
                    .child(icons::render(Glyph::Command, IconSize::Sm, t.text_dim, t))
                    .child(ellipsis_text(caption)),
            };
            buttons = buttons.child(button);
        }
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .child(dialog.child(buttons)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Action::*, ColorLabel, Direction, PAGE, Side, color_swatch_hex, result_controls,
        star_color, starts_control_group,
    };
    use crate::ui::kit::tokens::{ThemeTokens, contrast_ratio};
    use std::collections::HashSet;

    #[test]
    fn copy_results_offer_only_read_only_navigation_even_with_a_retry_waiting() {
        assert_eq!(result_controls(0, PAGE), [Back, Close]);
        assert_eq!(result_controls(0, PAGE + 1), [Back, Close, Page(true)]);
        assert_eq!(result_controls(1, 2 * PAGE), [Back, Close, Page(false)]);
        assert_eq!(
            result_controls(1, 2 * PAGE + 1),
            [Back, Close, Page(false), Page(true)]
        );
        assert_eq!(Back.resume_focus(None, 1.), Some(Results));
        assert_eq!(Results.resume_focus(None, 1.), None);
    }

    #[test]
    fn focus_after_fit_or_relink_stays_on_navigation_and_never_on_a_write() {
        let left = Some(Side::Left);
        assert_eq!(Link.resume_focus(left, 2.), Some(Link));
        assert_eq!(SwitchPane.resume_focus(left, 1.), Some(SwitchPane));
        assert_eq!(SwitchPane.resume_focus(None, 2.), Some(Link));
        assert_eq!(Fit.resume_focus(left, 1.), Some(Zoom(true)));
        let pan = Pan(Direction::Right);
        assert_eq!(pan.resume_focus(left, 1.), Some(Zoom(true)));
        assert_eq!(pan.resume_focus(left, 4.), Some(pan));
        for action in [
            Rate(0),
            Rate(5),
            Replay(false),
            Replay(true),
            Pick,
            Commit,
            Retry,
        ] {
            assert!(action.resume_focus(left, 2.).is_none());
        }
    }

    #[test]
    fn culling_swatches_are_distinct_and_star_color_clears_wcag_aa_on_all_themes() {
        use ColorLabel::*;
        let swatches: HashSet<u32> = [Red, Orange, Yellow, Green, Blue, Purple, Gray]
            .into_iter()
            .map(color_swatch_hex)
            .collect();
        assert_eq!(swatches.len(), 7);
        for id in ["graphite", "oled", "studio", "glacier", "daylight", "paper"] {
            let t = ThemeTokens::for_theme(id);
            let star = star_color(t);
            assert!(
                contrast_ratio(star, t.surface) >= 4.5,
                "star contrast on surface too low for theme {id}"
            );
            assert!(
                contrast_ratio(star, t.selected) >= 4.5,
                "star contrast on selected too low for theme {id}"
            );
        }
        assert!(!starts_control_group(Close, None));
        assert!(starts_control_group(Zoom(false), Some(Step(true))));
        assert!(!starts_control_group(Zoom(true), Some(Zoom(false))));
        assert!(starts_control_group(Rate(0), Some(Reload)));
        assert!(!starts_control_group(Rate(1), Some(Rate(0))));
        assert!(starts_control_group(Pick, Some(Rejects)));
    }
}
