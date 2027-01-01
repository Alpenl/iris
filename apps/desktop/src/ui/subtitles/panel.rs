//! The subtitle menu above the playback dock.
use super::layout::{Adjustment, Layout};
use super::{Desktop, Primary, Secondary, SubtitleAction, SubtitleSlot, command_button};
use crate::ui::{
    controls::{delay_label, track_labels},
    kit::{self, ButtonSize, ButtonStyle, ButtonVariant, Glyph, MenuLine, MenuScroll},
};
use gpui::{Context, FocusHandle, KeyDownEvent, SharedString, Window, div, prelude::*, px};
use iris_app::{Action, LoadId, shortcuts::Command};
use iris_media::SubtitleSnapshot;
use std::{cell::Cell, iter, rc::Rc};

pub(super) struct Panel {
    owner: LoadId,
    prior: FocusHandle,
    rows: Vec<(Item, FocusHandle)>,
    fold: Cell<Option<Fold>>,
    scroll: MenuScroll,
}

/// The part of the menu that is unfolded. One at a time keeps it short.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fold {
    Second,
    Style,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Item {
    Embedded(u32),
    Select(SubtitleSlot, Option<u32>),
    Remove(u32),
    Load(SubtitleSlot),
    Fold(Fold),
    Swap,
    Reset,
    Earlier,
    Later,
    Previous,
    Next,
    Layout(Adjustment),
}

impl Item {
    /// Every control in the order in which it is drawn.
    fn all(snapshot: &SubtitleSnapshot) -> Vec<Self> {
        let tracks = || snapshot.tracks.iter().copied();
        iter::once(Self::Select(Primary, None))
            .chain((snapshot.embedded.iter()).map(|track| Self::Embedded(track.id)))
            .chain(tracks().flat_map(|id| [Self::Select(Primary, Some(id)), Self::Remove(id)]))
            .chain([
                Self::Load(Primary),
                Self::Fold(Fold::Second),
                Self::Select(Secondary, None),
            ])
            .chain(tracks().map(|id| Self::Select(Secondary, Some(id))))
            .chain([
                Self::Load(Secondary),
                Self::Swap,
                Self::Reset,
                Self::Earlier,
                Self::Later,
                Self::Previous,
                Self::Next,
                Self::Fold(Fold::Style),
                Self::Layout(Adjustment::Scale(-1)),
                Self::Layout(Adjustment::Scale(1)),
                Self::Layout(Adjustment::Follow),
                Self::Layout(Adjustment::Gap(-1)),
                Self::Layout(Adjustment::Gap(1)),
                Self::Layout(Adjustment::Reset),
            ])
            .collect()
    }

    fn id(self) -> SharedString {
        let slot = |slot| if slot == Primary { "" } else { "second-" };
        match self {
            Self::Select(at, None) => format!("subtitle-{}off", slot(at)),
            Self::Select(at, Some(id)) => format!("subtitle-{}track-{id}", slot(at)),
            Self::Embedded(id) => format!("subtitle-embedded-{id}"),
            Self::Remove(id) => format!("subtitle-remove-{id}"),
            Self::Load(at) => format!("subtitle-{}load", slot(at)),
            Self::Fold(Fold::Second) => "subtitle-second".into(),
            Self::Fold(Fold::Style) => "subtitle-style".into(),
            Self::Swap => "subtitle-swap".into(),
            Self::Reset => "subtitle-reset".into(),
            Self::Earlier => "subtitle-earlier".into(),
            Self::Later => "subtitle-later".into(),
            Self::Previous => "subtitle-previous".into(),
            Self::Next => "subtitle-next".into(),
            Self::Layout(Adjustment::Scale(step)) => format!("subtitle-size-{step}"),
            Self::Layout(Adjustment::Follow) => "subtitle-follow".into(),
            Self::Layout(Adjustment::Gap(step)) => format!("subtitle-gap-{step}"),
            Self::Layout(Adjustment::Reset) => "subtitle-style-reset".into(),
        }
        .into()
    }

    fn visible(self, fold: Option<Fold>, snapshot: &SubtitleSnapshot, layout: Layout) -> bool {
        if snapshot.tracks.is_empty() {
            return match self {
                Self::Load(_) => true,
                // The player draws an embedded track with the file's own style.
                Self::Select(Primary, _) | Self::Embedded(_) | Self::Earlier | Self::Later => {
                    !snapshot.embedded.is_empty()
                }
                Self::Reset => snapshot.delay_ms != 0,
                Self::Previous | Self::Next => snapshot.embedded_selected.is_some(),
                _ => false,
            };
        }
        let second = fold == Some(Fold::Second);
        let style = fold == Some(Fold::Style);
        match self {
            Self::Select(Secondary, _) | Self::Load(Secondary) => second,
            Self::Swap => second && snapshot.selected.iter().any(Option::is_some),
            Self::Reset => snapshot.delay_ms != 0,
            Self::Layout(Adjustment::Gap(_)) => style && layout.follow,
            Self::Layout(Adjustment::Reset) => style && layout != Layout::default(),
            Self::Layout(_) => style,
            _ => true,
        }
    }
}

impl Desktop {
    pub(in crate::ui) fn subtitle_button(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let owner = self.subtitle_owner();
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let open = self.subtitles.is_open();
        let button = command_button(
            "subtitle-settings",
            a.label("字幕与同步", "Subtitles and sync"),
            &self.subtitles.settings,
            cx,
            move |view, window, cx| view.show_subtitles(owner, window, cx),
        )
        .aria_expanded(open);
        kit::style_icon_button(button, Glyph::Subtitles, false, open, false, t).when(!open, |v| {
            v.tooltip(kit::tooltip_view(t, a.label("字幕", "Subtitles"), None))
        })
    }

    /// Hidden subtitles read as switched off. Choosing a track shows them.
    fn shown_subtitles(&self) -> [Option<u32>; 2] {
        if self.subtitles.visible {
            self.subtitles.snapshot.selected
        } else {
            [None; 2]
        }
    }

    pub(in crate::ui) fn show_subtitles(
        &mut self,
        owner: Option<LoadId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(owner) = owner else {
            return;
        };
        if Some(owner) != self.subtitle_owner() || self.modal_open() || self.choosing {
            return;
        }
        self.cancel_speed(cx);
        self.cancel_preview(cx);
        let rows: Vec<_> = Item::all(&self.subtitles.snapshot)
            .into_iter()
            .map(|item| (item, cx.focus_handle()))
            .collect();
        let panel = Panel {
            owner,
            prior: window
                .focused(cx)
                .unwrap_or_else(|| self.subtitles.settings.clone()),
            rows,
            fold: Cell::default(),
            scroll: MenuScroll::default(),
        };
        let current = match self.subtitles.snapshot.embedded_selected {
            Some(id) => Item::Embedded(id),
            None => Item::Select(Primary, self.shown_subtitles()[0]),
        };
        let shown = || {
            panel
                .rows
                .iter()
                .filter(|(item, _)| self.offers(*item, None))
        };
        if let Some((_, focus)) = shown()
            .find(|(item, _)| *item == current)
            .or_else(|| shown().next())
        {
            window.focus(focus, cx);
        }
        self.subtitles.panel = Some(Rc::new(panel));
        self.message = None;
        cx.notify();
    }

    fn offers(&self, item: Item, fold: Option<Fold>) -> bool {
        item.visible(fold, &self.subtitles.snapshot, self.subtitles.layout)
    }

    pub(super) fn dismiss_subtitles(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(panel) = self.subtitles.panel.take() {
            if panel.rows.iter().any(|(_, focus)| focus.is_focused(window)) {
                window.focus(&panel.prior, cx);
            }
            cx.notify();
        }
    }

    pub(in crate::ui) fn subtitle_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = &self.subtitles.panel else {
            return;
        };
        if event.keystroke.key == "escape" {
            self.dismiss_subtitles(window, cx);
        } else {
            let fold = panel.fold.get();
            let rows: Vec<_> = panel
                .rows
                .iter()
                .filter(|(item, _)| self.offers(*item, fold))
                .map(|(_, focus)| focus)
                .collect();
            if !kit::menu_step(&rows, &event.keystroke, window, cx) {
                return;
            }
            cx.notify();
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    /// A button that is about to go away hands the focus to its neighbour.
    fn focus_subtitle_item(&self, item: Item, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(panel) = &self.subtitles.panel
            && let Some((_, focus)) = panel.rows.iter().find(|(row, _)| *row == item)
        {
            window.focus(focus, cx);
        }
    }

    fn subtitle_item(
        &mut self,
        item: Item,
        owner: LoadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let action = match item {
            Item::Load(slot) => {
                self.dismiss_subtitles(window, cx);
                return self.choose_subtitle(owner, slot, window, cx);
            }
            Item::Fold(fold) => {
                if let Some(panel) = &self.subtitles.panel {
                    let closed = panel.fold.get() != Some(fold);
                    panel.fold.set(closed.then_some(fold));
                }
                return cx.notify();
            }
            Item::Layout(adjustment) => {
                if adjustment == Adjustment::Reset {
                    let next = Item::Layout(Adjustment::Follow);
                    self.focus_subtitle_item(next, window, cx);
                }
                self.subtitles.layout.adjust(adjustment);
                return cx.notify();
            }
            Item::Previous | Item::Next => {
                let Some(action) = self
                    .subtitles
                    .snapshot
                    .seek_line(item == Item::Next, self.player.state().duration)
                else {
                    self.message = Some(self.appearance.label(
                        "当前方向没有可跳转的字幕",
                        "No subtitle line in this direction.",
                    ));
                    cx.notify();
                    return;
                };
                action
            }
            // A selection made while a file is being read wins over the
            // outstanding drop, even if it lands in the other slot.
            Item::Embedded(id) => {
                self.cancel_subtitle_read();
                self.subtitles.visible = true;
                self.subtitles.snapshot.select_embedded(Some(id))
            }
            Item::Select(Primary, None) => {
                self.cancel_subtitle_read();
                self.subtitles.rested = None;
                self.no_primary_subtitle()
            }
            Item::Select(slot, id) => {
                self.cancel_subtitle_read();
                if id.is_some() {
                    self.subtitles.visible = true;
                }
                SubtitleAction::Select(slot, id)
            }
            Item::Swap => {
                self.cancel_subtitle_read();
                SubtitleAction::Swap
            }
            Item::Remove(id) => SubtitleAction::Remove(id),
            Item::Earlier => SubtitleAction::DelayByMs(-100),
            Item::Later => SubtitleAction::DelayByMs(100),
            Item::Reset => {
                self.focus_subtitle_item(Item::Later, window, cx);
                SubtitleAction::ResetDelay
            }
        };
        self.perform(Action::Subtitle(action), cx);
    }

    pub(in crate::ui) fn subtitle_overlay(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        const INDENT: gpui::Pixels = px(24.);
        let panel = self.subtitles.panel.as_ref()?;
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let snapshot = &self.subtitles.snapshot;
        let layout = self.subtitles.layout;
        let fold = panel.fold.get();
        let shown = self.shown_subtitles();
        let control = |item: Item, label: String| {
            let (_, focus) = panel
                .rows
                .iter()
                .find(|(row, _)| *row == item && self.offers(item, fold))?;
            let live = Rc::clone(panel);
            let button = command_button(item.id(), label, focus, cx, move |view, window, cx| {
                if view.subtitle_owner() == Some(live.owner)
                    && view
                        .subtitles
                        .panel
                        .as_ref()
                        .is_some_and(|now| Rc::ptr_eq(now, &live))
                {
                    view.subtitle_item(item, live.owner, window, cx);
                }
            });
            Some((focus.is_focused(window), button))
        };
        let rule = || (false, kit::menu_divider(t).into_any_element());
        let colon = a.label("：", ": ");
        let off = a.label("关闭", "Off");
        let second = a.label("副字幕", "Secondary");
        let name = |id: u32| {
            let song = snapshot.song.as_ref();
            let kind = if song.is_some_and(|song| song.embedded == Some(id)) {
                a.label("内嵌", "Embedded")
            } else {
                a.label("字幕", "Subtitle")
            };
            format!("{kind} {id}")
        };
        let load = |slot: SubtitleSlot| {
            let (label, key) = match slot {
                Primary => (
                    a.label("加载字幕文件", "Load subtitle file"),
                    self.key_hint(Command::LoadSubtitle),
                ),
                Secondary => (a.label("加载副字幕文件", "Load secondary file"), None),
            };
            let (focused, button) = control(Item::Load(slot), label.to_owned())?;
            let line = kit::menu_line(button, t)
                .when(fold.is_some() && slot == Secondary, |v| v.pl(INDENT))
                .child(kit::menu_label(Glyph::Plus, label, t))
                .when_some(key, |v, key| v.child(kit::menu_value(key, t)));
            Some((focused, line.into_any_element()))
        };
        let stepper = |id: &'static str,
                       title: &'static str,
                       value: String,
                       reset: Option<Item>,
                       [less, more]: [(Item, &'static str); 2]| {
            let (at_less, less) = control(less.0, less.1.to_owned())?;
            let (at_more, more) = control(more.0, more.1.to_owned())?;
            let word = a.label("还原", "Reset");
            let reset = reset.and_then(|item| control(item, format!("{word}{colon}{title}")));
            let at_reset = reset.as_ref().is_some_and(|(focused, _)| *focused);
            let line = kit::menu_stepper(
                id,
                title,
                value,
                reset.map(|(_, button)| kit::menu_reset(button, word, t)),
                [less, more],
                t,
            );
            Some((at_less || at_more || at_reset, line.into_any_element()))
        };
        let mut lines: Vec<MenuLine> = Vec::new();

        if snapshot.tracks.is_empty() && snapshot.embedded.is_empty() {
            let note = kit::vstack(1.)
                .flex_1()
                .min_w(px(0.))
                .child(
                    div()
                        .text_color(t.text_dim)
                        .child(a.label("还没有字幕", "No subtitles")),
                )
                .child(
                    div()
                        .text_size(t.text_xs)
                        .text_color(t.text_faint)
                        .child(a.label(
                            "把文件拖进画面也能加载，上半边为副字幕",
                            "You can also drop a file on the picture. The top half is for the secondary.",
                        )),
                );
            let note = kit::menu_group(t).py(px(5.)).child(note);
            lines.push((false, note.into_any_element()));
        }
        for id in iter::once(None).chain(snapshot.tracks.iter().copied().map(Some)) {
            let label = id.map_or_else(|| off.to_owned(), name);
            let full = format!("{}{colon}{label}", a.label("主字幕", "Primary"));
            let Some((focused, button)) = control(Item::Select(Primary, id), full) else {
                continue;
            };
            let chosen = shown[0] == id && (id.is_some() || snapshot.embedded_selected.is_none());
            let choice = kit::menu_choice(button, label, chosen, t);
            let remove = id.and_then(|id| {
                let label = format!("{} {}", a.label("卸载", "Unload"), name(id));
                let (focused, button) = control(Item::Remove(id), label.clone())?;
                let tip = kit::tooltip_view(t, label, None);
                let glyph = Glyph::Close;
                let button = kit::style_icon_button(button, glyph, true, false, false, t);
                Some((focused, button.tooltip(tip)))
            });
            lines.push(match remove {
                Some((removing, remove)) => {
                    let line = kit::hstack(2.)
                        .flex_none()
                        .w_full()
                        .child(choice.flex_1().min_w(px(0.)))
                        .child(remove);
                    (focused || removing, line.into_any_element())
                }
                None => (focused, choice.into_any_element()),
            });
            if id.is_none() {
                let word = a.label("内嵌字幕", "Embedded");
                let names = track_labels(&snapshot.embedded, word, a);
                for (track, label) in snapshot.embedded.iter().zip(names) {
                    let full = format!("{word}{colon}{label}");
                    lines.extend(control(Item::Embedded(track.id), full).map(
                        |(focused, button)| {
                            let chosen = snapshot.embedded_selected == Some(track.id);
                            let line = kit::menu_choice(button, label, chosen, t);
                            (focused, line.into_any_element())
                        },
                    ));
                }
            }
        }
        lines.extend(load(Primary));

        let value = shown[1].map_or_else(|| off.to_owned(), name);
        let label = format!("{second}{colon}{value}");
        if let Some((focused, button)) = control(Item::Fold(Fold::Second), label) {
            lines.push(rule());
            let value = div()
                .flex_none()
                .text_size(t.text_sm)
                .text_color(t.text_dim)
                .child(value);
            let line = kit::menu_fold(button, second, fold == Some(Fold::Second), Some(value), t);
            lines.push((focused, line.into_any_element()));
        }
        for id in iter::once(None).chain(snapshot.tracks.iter().copied().map(Some)) {
            let label = id.map_or_else(|| off.to_owned(), name);
            let full = format!("{second}{colon}{label}");
            lines.extend(
                control(Item::Select(Secondary, id), full).map(|(focused, button)| {
                    let line = kit::menu_choice(button, label, shown[1] == id, t).pl(INDENT);
                    (focused, line.into_any_element())
                }),
            );
        }
        lines.extend(load(Secondary));
        let swap = a.label("与主字幕互换", "Swap with primary");
        lines.extend(
            control(Item::Swap, swap.to_owned()).map(|(focused, button)| {
                let line = kit::menu_line(button, t)
                    .pl(INDENT)
                    .child(kit::ellipsis_text(swap));
                (focused, line.into_any_element())
            }),
        );

        lines.extend(stepper(
            "subtitle-delay",
            a.label("时间偏移", "Timing"),
            delay_label(snapshot.delay_ms),
            Some(Item::Reset),
            [
                (Item::Earlier, a.label("提前 0.1 秒", "0.1 seconds earlier")),
                (Item::Later, a.label("延后 0.1 秒", "0.1 seconds later")),
            ],
        ));
        let previous = a.label("上一句", "Previous line");
        let next = a.label("下一句", "Next line");
        if let Some(((at_previous, before), (at_next, after))) =
            control(Item::Previous, previous.to_owned()).zip(control(Item::Next, next.to_owned()))
        {
            let style = ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Sm);
            let line = kit::menu_group(t)
                .py(px(3.))
                .gap(px(6.))
                .child(kit::style_button(before, style, t).flex_1().child(previous))
                .child(kit::style_button(after, style, t).flex_1().child(next));
            lines.push((at_previous || at_next, line.into_any_element()));
        }

        let style = a.label("字幕样式", "Subtitle style");
        if let Some((focused, button)) = control(Item::Fold(Fold::Style), style.to_owned()) {
            lines.push(rule());
            let line = kit::menu_fold(button, style, fold == Some(Fold::Style), None, t);
            lines.push((focused, line.into_any_element()));
        }
        lines.extend(stepper(
            "subtitle-size",
            a.label("大小", "Size"),
            format!("{:.0}%", layout.scale() * 100.),
            None,
            [
                (
                    Item::Layout(Adjustment::Scale(-1)),
                    a.label("缩小字幕", "Smaller subtitles"),
                ),
                (
                    Item::Layout(Adjustment::Scale(1)),
                    a.label("放大字幕", "Larger subtitles"),
                ),
            ],
        ));
        let follow = a.label("副字幕跟着主字幕", "Secondary follows primary");
        let label = format!(
            "{follow}{colon}{}",
            if layout.follow {
                a.label("开", "on")
            } else {
                a.label("关", "off")
            }
        );
        lines.extend(
            control(Item::Layout(Adjustment::Follow), label).map(|(focused, button)| {
                let line = kit::menu_switch(button, follow, None, layout.follow, t);
                (focused, line.into_any_element())
            }),
        );
        lines.extend(stepper(
            "subtitle-gap",
            a.label("间距", "Gap"),
            format!("{}%", layout.gap),
            None,
            [
                (
                    Item::Layout(Adjustment::Gap(-1)),
                    a.label("减小间距", "Smaller gap"),
                ),
                (
                    Item::Layout(Adjustment::Gap(1)),
                    a.label("增大间距", "Larger gap"),
                ),
            ],
        ));
        let reset = a.label("还原样式", "Reset style");
        lines.extend(
            control(Item::Layout(Adjustment::Reset), reset.to_owned()).map(|(focused, button)| {
                let line = kit::menu_line(button, t)
                    .text_color(t.text_muted)
                    .child(kit::ellipsis_text(reset));
                (focused, line.into_any_element())
            }),
        );

        Some(self.dock_menu(
            [
                "subtitle-panel",
                a.label("字幕与同步", "Subtitles and sync"),
            ],
            &panel.scroll,
            lines,
            Self::dismiss_subtitles,
            window,
            cx,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn visible(snapshot: &SubtitleSnapshot, fold: Option<Fold>, layout: Layout) -> Vec<Item> {
        Item::all(snapshot)
            .into_iter()
            .filter(|item| item.visible(fold, snapshot, layout))
            .collect()
    }

    #[test]
    fn an_empty_menu_only_loads_files() {
        let empty = SubtitleSnapshot::default();
        for fold in [None, Some(Fold::Second), Some(Fold::Style)] {
            assert_eq!(
                visible(&empty, fold, Layout::default()),
                [Item::Load(Primary), Item::Load(Secondary)]
            );
        }
    }

    fn embedded() -> SubtitleSnapshot {
        SubtitleSnapshot {
            embedded: (1..=2)
                .map(|id| iris_media::TrackName {
                    id,
                    language: None,
                    title: None,
                })
                .collect(),
            ..SubtitleSnapshot::default()
        }
    }

    #[test]
    fn an_embedded_track_brings_a_switch_and_timing_but_no_style() {
        assert_eq!(
            visible(&embedded(), Some(Fold::Style), Layout::default()),
            [
                Item::Select(Primary, None),
                Item::Embedded(1),
                Item::Embedded(2),
                Item::Load(Primary),
                Item::Load(Secondary),
                Item::Earlier,
                Item::Later,
            ]
        );
    }

    #[test]
    fn active_embedded_track_offers_line_navigation_without_a_sidecar() {
        let mut snapshot = embedded();
        snapshot.embedded_selected = Some(1);
        let items = visible(&snapshot, None, Layout::default());
        assert!(items.contains(&Item::Next) && items.contains(&Item::Previous));
    }

    #[test]
    fn a_fold_only_adds_its_own_rows() {
        let snapshot = SubtitleSnapshot {
            tracks: vec![3, 7],
            selected: [Some(3), None],
            ..SubtitleSnapshot::default()
        };
        let layout = Layout::default();
        let closed = visible(&snapshot, None, layout);
        assert!(!closed.contains(&Item::Load(Secondary)));
        assert!(!closed.contains(&Item::Reset));
        for (fold, added) in [
            (
                Fold::Second,
                vec![
                    Item::Select(Secondary, None),
                    Item::Select(Secondary, Some(3)),
                    Item::Select(Secondary, Some(7)),
                    Item::Load(Secondary),
                    Item::Swap,
                ],
            ),
            (
                Fold::Style,
                vec![
                    Item::Layout(Adjustment::Scale(-1)),
                    Item::Layout(Adjustment::Scale(1)),
                    Item::Layout(Adjustment::Follow),
                ],
            ),
        ] {
            let open = visible(&snapshot, Some(fold), layout);
            let start = open.iter().position(|item| *item == Item::Fold(fold));
            let start = start.expect("the fold keeps its own row") + 1;
            assert_eq!(open[start..start + added.len()], added);
            assert_eq!(open.len(), closed.len() + added.len());
        }
    }

    #[test]
    fn every_control_has_its_own_identity() {
        let items = Item::all(&SubtitleSnapshot {
            tracks: (1..=8).collect(),
            ..embedded()
        });
        let ids: HashSet<_> = items.iter().map(|item| item.id()).collect();
        assert_eq!(ids.len(), items.len());
    }
}
