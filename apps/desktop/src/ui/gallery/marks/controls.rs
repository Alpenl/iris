use super::{Appearance, Criteria, Desktop, Panel};
use crate::ui::{
    controls::command_button,
    kit::{self, Glyph},
};
use gpui::{Context, Div, FontWeight, Stateful, Toggled, div, prelude::*, px};
use iris_plugin_host::culling::{
    ColorLabel, PhotoColorFilter as Color, PhotoRatingFilter as Rating,
};

fn color_swatch_hex(label: ColorLabel) -> u32 {
    match label {
        ColorLabel::Red => 0xe75654,
        ColorLabel::Orange => 0xef913a,
        ColorLabel::Yellow => 0xe7be43,
        ColorLabel::Green => 0x48b683,
        ColorLabel::Blue => 0x528dea,
        ColorLabel::Purple => 0xa079d7,
        ColorLabel::Gray => 0x94979e,
    }
}

#[derive(Clone, Copy)]
pub(super) enum Field {
    Rating,
    Color,
    Rejection,
}

impl Field {
    pub(super) fn next(self, mut criteria: Criteria) -> Criteria {
        use ColorLabel::*;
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
                    Color::Any => Color::Label(Red),
                    Color::Label(Red) => Color::Label(Orange),
                    Color::Label(Orange) => Color::Label(Yellow),
                    Color::Label(Yellow) => Color::Label(Green),
                    Color::Label(Green) => Color::Label(Blue),
                    Color::Label(Blue) => Color::Label(Purple),
                    Color::Label(Purple) => Color::Label(Gray),
                    Color::Label(Gray) => Color::Unlabelled,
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
        use ColorLabel::*;
        Some(match self {
            Self::Rating => match criteria.rating {
                Rating::Any => return None,
                Rating::Exact(n) => {
                    if a.english() {
                        if n == 1 {
                            "1 star".into()
                        } else {
                            format!("{n} stars")
                        }
                    } else {
                        format!("{n} 星")
                    }
                }
                Rating::Unrated => a.label("未评分", "Unrated").into(),
                Rating::AtLeast(n) => format!("≥ {n}"),
            },
            Self::Color => match criteria.color {
                Color::Any => return None,
                Color::Unlabelled => a.label("无色标", "No label"),
                Color::Label(Red) => a.label("红色", "Red"),
                Color::Label(Orange) => a.label("橙色", "Orange"),
                Color::Label(Yellow) => a.label("黄色", "Yellow"),
                Color::Label(Green) => a.label("绿色", "Green"),
                Color::Label(Blue) => a.label("蓝色", "Blue"),
                Color::Label(Purple) => a.label("紫色", "Purple"),
                Color::Label(Gray) => a.label("灰色", "Gray"),
            }
            .into(),
            Self::Rejection => match criteria.rejected {
                None => return None,
                Some(false) => a.label("未淘汰", "Kept"),
                Some(true) => a.label("已淘汰", "Rejected"),
            }
            .into(),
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
                let next_value = field.value(next, a).unwrap_or_else(|| any.into());
                let spoken = if a.english() {
                    format!("Filter photos by {label} · {chosen}")
                } else {
                    format!("按{label}筛选照片 · {chosen}")
                };
                let count = self.gallery.rows.len();
                let hint = if self.gallery.marks.active() && count == 0 {
                    let empty = self.gallery.marks.empty_label(a);
                    format!(
                        "{empty} {} · {next_value}",
                        a.label("下个条件", "Next choice")
                    )
                } else if a.english() {
                    format!(
                        "{count} items. Next choice · {next_value}. Choose Photos to clear filters."
                    )
                } else {
                    format!("共 {count} 项。下个条件 · {next_value}。选择“图片”清除筛选。")
                };
                let caption = match field {
                    Field::Rating => a.label("按评分", "Rating"),
                    Field::Color => a.label("按色标", "Color"),
                    Field::Rejection => a.label("淘汰状态", "Status"),
                };
                let mount = self.gallery.mount.clone();
                let identity = focus.clone();
                let swatch = match field {
                    Field::Color => match current.color {
                        Color::Label(c) => Some(color_swatch_hex(c)),
                        _ => None,
                    },
                    _ => None,
                };
                let leading_glyph = match field {
                    Field::Rating => Some(if active { Glyph::StarFill } else { Glyph::Star }),
                    Field::Rejection => match current.rejected {
                        Some(true) => Some(Glyph::Close),
                        Some(false) => Some(Glyph::Check),
                        None => None,
                    },
                    Field::Color => None,
                };
                let rejected_active =
                    matches!(field, Field::Rejection) && current.rejected == Some(true);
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
                .cursor_pointer()
                .text_size(t.text_xs)
                .aria_description(hint)
                .aria_toggled(if active {
                    Toggled::True
                } else {
                    Toggled::False
                })
                .when(active && rejected_active, |el| {
                    el.bg(t.danger_tint)
                        .border_color(t.danger)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.danger)
                })
                .when(active && !rejected_active, |el| {
                    el.bg(t.accent_tint)
                        .border_color(t.accent)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.accent)
                })
                .when(!active, |el| {
                    el.bg(t.surface)
                        .border_color(t.line)
                        .text_color(t.text_dim)
                        .hover(move |s| s.bg(t.hover).text_color(t.text))
                })
                .active(move |s| s.bg(t.selected))
                .focus_visible(move |s| s.border_color(t.accent))
                .when_some(swatch, |el, hex| el.child(kit::color_dot(hex, 7., t)))
                .when_some(leading_glyph, |el, g| {
                    let color = if rejected_active {
                        t.danger
                    } else if active {
                        t.accent
                    } else {
                        t.text_faint
                    };
                    el.child(kit::icons::render_px(g, px(11.), color))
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
