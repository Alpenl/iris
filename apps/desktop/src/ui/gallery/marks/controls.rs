use super::{Appearance, Criteria, Desktop, Panel};
use crate::ui::{
    controls::command_button,
    kit::{self, Glyph},
};
use gpui::{Context, Div, FontWeight, Stateful, Toggled, div, prelude::*, px};
use iris_plugin_host::culling::{
    ColorLabel, PhotoColorFilter as Color, PhotoRatingFilter as Rating,
};

const COLORS: [(ColorLabel, &str, &str, u32); 7] = [
    (ColorLabel::Red, "红色", "Red", 0xe75654),
    (ColorLabel::Orange, "橙色", "Orange", 0xef913a),
    (ColorLabel::Yellow, "黄色", "Yellow", 0xe7be43),
    (ColorLabel::Green, "绿色", "Green", 0x48b683),
    (ColorLabel::Blue, "蓝色", "Blue", 0x528dea),
    (ColorLabel::Purple, "紫色", "Purple", 0xa079d7),
    (ColorLabel::Gray, "灰色", "Gray", 0x94979e),
];

fn color_swatch_hex(label: ColorLabel) -> u32 {
    COLORS
        .iter()
        .find_map(|&(c, _, _, hex)| (c == label).then_some(hex))
        .unwrap_or(0x94979e)
}

#[derive(Clone, Copy)]
pub(super) enum Field {
    Rating,
    Color,
    Rejection,
}

impl Field {
    pub(super) fn next(self, mut criteria: Criteria) -> Criteria {
        match self {
            Self::Rating => {
                criteria.rating = match criteria.rating {
                    Rating::Any => Rating::Exact(5),
                    Rating::Exact(n @ 2..=5) => Rating::Exact(n - 1),
                    Rating::Exact(1) => Rating::Unrated,
                    _ => Rating::Any,
                }
            }
            Self::Color => {
                criteria.color = match criteria.color {
                    Color::Any => Color::Label(COLORS[0].0),
                    Color::Label(current) => COLORS
                        .iter()
                        .position(|&(c, ..)| c == current)
                        .and_then(|idx| COLORS.get(idx + 1))
                        .map_or(Color::Unlabelled, |&(next, ..)| Color::Label(next)),
                    Color::Unlabelled => Color::Any,
                }
            }
            Self::Rejection => {
                criteria.rejected = match criteria.rejected {
                    None => Some(false),
                    Some(false) => Some(true),
                    Some(true) => None,
                }
            }
        }
        criteria
    }

    fn id(self) -> &'static str {
        match self {
            Self::Rating => "gallery-rating-filter",
            Self::Color => "gallery-color-filter",
            Self::Rejection => "gallery-rejection-filter",
        }
    }

    fn label(self, a: Appearance) -> &'static str {
        match self {
            Self::Rating => a.label("评分", "Rating"),
            Self::Color => a.label("色标", "Color"),
            Self::Rejection => a.label("淘汰状态", "Rejection status"),
        }
    }

    pub(super) fn value(self, criteria: Criteria, a: Appearance) -> Option<String> {
        Some(match self {
            Self::Rating => match criteria.rating {
                Rating::Any => return None,
                Rating::Exact(1) if a.english() => "1 star".into(),
                Rating::Exact(n) if a.english() => format!("{n} stars"),
                Rating::Exact(n) => format!("{n} 星"),
                Rating::Unrated => a.label("未评分", "Unrated").into(),
                Rating::AtLeast(n) => format!("≥ {n}"),
            },
            Self::Color => match criteria.color {
                Color::Any => return None,
                Color::Unlabelled => a.label("无色标", "No label"),
                Color::Label(label) => COLORS
                    .iter()
                    .find_map(|&(c, zh, en, _)| (c == label).then(|| a.label(zh, en)))
                    .unwrap_or(""),
            }
            .into(),
            Self::Rejection => match criteria.rejected {
                None => return None,
                Some(false) => a.label("未淘汰", "Kept").into(),
                Some(true) => a.label("已淘汰", "Rejected").into(),
            },
        })
    }
}

impl Desktop {
    pub(in crate::ui::gallery) fn mark_controls(
        &self,
        panel: &Panel,
        cx: &Context<Self>,
    ) -> Vec<Stateful<Div>> {
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let current = self.gallery.marks.criteria;
        [Field::Rating, Field::Color, Field::Rejection]
            .into_iter()
            .zip(&panel.mark_buttons)
            .map(|(field, focus)| {
                let next = field.next(current);
                let value = field.value(current, a);
                let active = value.is_some();
                let label = field.label(a);
                let any = a.label("不限", "Any");
                let chosen = value.as_deref().unwrap_or(any);
                let next_val = field.value(next, a).unwrap_or_else(|| any.into());
                let spoken = if a.english() {
                    format!("Filter photos by {label} · {chosen}")
                } else {
                    format!("按{label}筛选照片 · {chosen}")
                };
                let count = self.gallery.rows.len();
                let hint = if self.gallery.marks.active() && count == 0 {
                    format!(
                        "{} {} · {next_val}",
                        self.gallery.marks.empty_label(a),
                        a.label("下个条件", "Next choice")
                    )
                } else if a.english() {
                    format!(
                        "{count} items. Next choice · {next_val}. Choose Photos to clear filters."
                    )
                } else {
                    format!("共 {count} 项。下个条件 · {next_val}。选择“图片”清除筛选。")
                };
                let caption = match field {
                    Field::Rating => a.label("按评分", "Rating"),
                    Field::Color => a.label("按色标", "Color"),
                    Field::Rejection => a.label("淘汰状态", "Status"),
                };
                let (mount, identity) = (self.gallery.mount.clone(), focus.clone());
                let swatch = match (field, current.color) {
                    (Field::Color, Color::Label(c)) => Some(color_swatch_hex(c)),
                    _ => None,
                };
                let leading_glyph = match (field, current.rejected) {
                    (Field::Rating, _) => Some(if active { Glyph::StarFill } else { Glyph::Star }),
                    (Field::Rejection, Some(true)) => Some(Glyph::Close),
                    (Field::Rejection, Some(false)) => Some(Glyph::Check),
                    _ => None,
                };
                let rejected_active =
                    matches!(field, Field::Rejection) && current.rejected == Some(true);
                let (bg, border, fg, icon_fg) = if !active {
                    (t.surface, t.line, t.text_dim, t.text_faint)
                } else if rejected_active {
                    (t.danger_tint, t.danger, t.danger, t.danger)
                } else {
                    (t.accent_tint, t.accent, t.accent, t.accent)
                };
                command_button(field.id(), spoken, focus, cx, move |view, window, cx| {
                    if view.gallery_live(&mount)
                        && view.gallery.marks.criteria == current
                        && view.mark_filters_available()
                        && let Some(panel) = view.gallery.panel.as_mut()
                        && panel.mark_buttons.contains(&identity)
                    {
                        panel.preview = false;
                        window.focus(&identity, cx);
                        view.filter_marks(next, window, cx);
                    }
                })
                .flex_1()
                .min_w_0()
                .h(px(22.))
                .px(px(5.))
                .flex()
                .items_center()
                .justify_center()
                .gap(px(4.))
                .rounded(t.r_sm)
                .border_1()
                .border_color(border)
                .bg(bg)
                .text_color(fg)
                .when(active, |el| el.font_weight(FontWeight::MEDIUM))
                .when(!active, |el| {
                    el.hover(move |s| s.bg(t.hover).text_color(t.text))
                })
                .cursor_pointer()
                .text_size(t.text_xs)
                .aria_description(hint)
                .aria_toggled(if active {
                    Toggled::True
                } else {
                    Toggled::False
                })
                .active(move |s| s.bg(t.selected))
                .focus_visible(move |s| s.border_color(t.accent))
                .when_some(swatch, |el, hex| el.child(kit::color_dot(hex, 7., t)))
                .when_some(leading_glyph, |el, g| {
                    el.child(kit::icons::render_px(g, px(11.), icon_fg))
                })
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .child(value.unwrap_or_else(|| caption.to_owned())),
                )
            })
            .collect()
    }
}
