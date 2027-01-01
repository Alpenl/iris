use super::*;
use crate::ui::{controls::time_label, tools::COLUMN_PAD};
use gpui::{AnyElement, SharedString, relative};
use kit::{BadgeTone, ButtonSize, ButtonStyle, ButtonVariant, Glyph, IconSize, ThemeTokens};
use std::ops::Range;

/// The ground of a row under the pointer reaches past its text and picture.
const BLEED: f32 = 8.;
/// A shorter list is seen at a glance and needs no search.
pub(super) const SEARCHED: usize = 12;

pub(super) fn empty_list_view(glyph: Glyph, message: &'static str, t: ThemeTokens) -> Div {
    div()
        .w_full()
        .px(px(16.))
        .py(px(12.))
        .flex()
        .flex_col()
        .items_center()
        .gap(px(8.))
        .child(kit::icons::render(glyph, IconSize::Lg, t.text_faint, t))
        .child(
            div()
                .text_center()
                .text_size(t.text_sm)
                .text_color(t.text_dim)
                .child(message),
        )
}

pub(super) fn listbox_frame(
    focus: &FocusHandle,
    a11y_id: &'static str,
    aria_label: impl Into<gpui::SharedString>,
    size_of_set: usize,
) -> Stateful<Div> {
    div()
        .id(focus)
        .track_focus(focus)
        .accessibility_id(a11y_id)
        .role(Role::ListBox)
        .aria_label(aria_label.into())
        .aria_orientation(Orientation::Vertical)
        .aria_size_of_set(size_of_set)
        .w_full()
        .flex_1()
        .min_h_0()
        .overflow_hidden()
}

pub(super) fn subview_status_bar(
    id: &'static str,
    message: &'static str,
    t: ThemeTokens,
) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Status)
        .aria_label(message)
        .flex_none()
        .w_full()
        .px(px(COLUMN_PAD))
        .pt(px(10.))
        .text_size(t.text_sm)
        .text_color(t.text_dim)
        .child(message)
}

pub(super) struct ListOptionSpec {
    pub id: (&'static str, u64),
    pub a11y_id: String,
    pub aria_label: String,
    pub index: usize,
    pub size: usize,
    pub selected: bool,
    pub list_focused: bool,
    pub height: f32,
    pub unselected_color: gpui::Rgba,
}

pub(super) fn listbox_option(
    spec: ListOptionSpec,
    t: ThemeTokens,
    window: &Window,
    cx: &Context<Desktop>,
    on_select: impl Fn(&mut Desktop, &mut Window, &mut Context<Desktop>) + Clone + 'static,
) -> Stateful<Div> {
    let weak = cx.weak_entity();
    let click = on_select.clone();
    div()
        .id(spec.id)
        .accessibility_id(spec.a11y_id)
        .role(Role::ListBoxOption)
        .aria_label(spec.aria_label)
        .aria_selected(spec.selected)
        .aria_position_in_set(spec.index)
        .aria_size_of_set(spec.size)
        .when(spec.selected && spec.list_focused, |el| {
            el.aria_active_descendant()
        })
        .relative()
        .flex()
        .px(px(10.))
        .h(px(spec.height))
        .w_full()
        .rounded(t.r_sm)
        .overflow_hidden()
        .cursor_pointer()
        .when(spec.selected, |el| {
            el.bg(t.selected).text_color(t.text).when(
                spec.list_focused && window.last_input_was_keyboard(),
                |el| el.child(kit::kb_focus_ring_overlay(t)),
            )
        })
        .when(!spec.selected, |el| {
            el.text_color(spec.unselected_color)
                .hover(move |s| s.bg(t.hover).text_color(t.text))
        })
        .active(move |s| s.bg(t.selected))
        .on_click(cx.listener(move |desktop, _, window, cx| click(desktop, window, cx)))
        .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
            let _ = weak.update(cx, |desktop, cx| on_select(desktop, window, cx));
        })
}

pub(super) fn bind_page_scroll(
    mut listbox: Stateful<Div>,
    cx: &Context<Desktop>,
    on_move: impl Fn(&mut Desktop, &'static str, &mut Window, &mut Context<Desktop>) + Clone + 'static,
) -> Stateful<Div> {
    for (action, key) in [
        (AccessibleAction::ScrollUp, "pageup"),
        (AccessibleAction::ScrollDown, "pagedown"),
    ] {
        let weak = cx.weak_entity();
        let on_move = on_move.clone();
        listbox = listbox.on_a11y_action(action, move |_, window, cx| {
            let _ = weak.update(cx, |desktop, cx| on_move(desktop, key, window, cx));
        });
    }
    listbox
}

pub(super) fn subview_header_bar(
    left: impl IntoElement,
    count: Option<usize>,
    t: ThemeTokens,
) -> Div {
    div()
        .flex_none()
        .w_full()
        .min_h(px(30.))
        .px(px(COLUMN_PAD))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(6.))
        .text_color(t.text_dim)
        .child(left)
        .when_some(count, |el, count| {
            el.child(
                div()
                    .flex_none()
                    .font_family(t.font_mono)
                    .text_size(t.text_xs)
                    .child(count.to_string()),
            )
        })
}

pub(super) fn subview_action_button<S: Into<SharedString>>(
    (id, spoken, caption): (String, S, &'static str),
    focus: &FocusHandle,
    (variant, selected): (ButtonVariant, bool),
    t: ThemeTokens,
    cx: &Context<Desktop>,
    on_click: impl Fn(&mut Desktop, &mut Window, &mut Context<Desktop>) + Clone + 'static,
) -> Stateful<Div> {
    let btn = command_button(id, spoken, focus, cx, on_click);
    let style = ButtonStyle::new(variant, ButtonSize::Xs).selected(selected);
    kit::style_button(btn, style, t).child(caption)
}

pub(super) fn subview_review_frame(
    id: &'static str,
    aria_label: String,
    danger: bool,
    t: ThemeTokens,
    build: impl FnOnce(Stateful<Div>) -> Stateful<Div>,
) -> Div {
    let card = build(
        div()
            .id(id)
            .role(Role::Status)
            .aria_label(aria_label)
            .w_full()
            .flex_1()
            .min_h_0()
            .overflow_scroll()
            .p(px(10.))
            .rounded(t.r_md)
            .bg(t.bg)
            .border_1()
            .border_color(if danger { t.danger } else { t.line_strong })
            .flex()
            .flex_col()
            .gap(px(8.)),
    );
    div()
        .flex_1()
        .min_h_0()
        .w_full()
        .p(px(8.))
        .flex()
        .flex_col()
        .child(card)
}

pub(super) fn subview_footer_bar() -> Div {
    div()
        .flex_none()
        .w_full()
        .px(px(COLUMN_PAD))
        .pt(px(10.))
        .pb(px(16.))
        .flex()
        .flex_wrap()
        .gap(px(6.))
}

impl Desktop {
    pub(super) fn gallery_option(
        &self,
        index: usize,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<Stateful<Div>> {
        let gallery = &self.gallery;
        let focus = if let Some(strip) = &gallery.strip {
            &strip.focus
        } else {
            &gallery.panel.as_ref()?.list
        };
        let rows = &gallery.rows;
        let row = rows.at(index)?;
        let title = if let Some(album) = &gallery.album {
            album.title(row.slot)?.to_owned()
        } else {
            let input = self.inputs.gallery_batch().items().get(row.slot)?;
            crate::startup::file_title(input.path()?)
        };
        let current = rows.target() == Some(row.slot);
        let selected = rows.cursor == Some(index);
        let list_focused = focus.is_focused(window);
        let ring = selected && list_focused && window.last_input_was_keyboard();
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let media = if row.photo {
            a.label("图片", "Photo")
        } else {
            a.label("影音", "Media")
        };
        let glyph = match kit::file_glyph(&title) {
            _ if row.photo => Glyph::Photo,
            _ if current => Glyph::Play,
            Glyph::Music => Glyph::Music,
            _ => Glyph::Video,
        };
        let status = if current {
            a.label("当前目标，", "Current item, ")
        } else {
            ""
        };
        let label = format!(
            "{status}{media}{}{title}{}",
            a.label("，", ", "),
            self.preview_label(row)
        );
        let mount = gallery.mount.clone();
        let pointer = mount.clone();
        let weak = cx.weak_entity();
        let id = match gallery.source {
            Some(source) => format!("gallery-source-{}-{}", source.scope, row.id),
            None => format!("gallery-option-{}", row.id),
        };
        let node = mount.option_node(index);
        let option = div()
            .id(("gallery-row", node))
            .accessibility_id(id)
            .role(Role::ListBoxOption)
            .aria_label(label)
            // AccessKit stores a zero-based index and adds one for UIA.
            .aria_position_in_set(index)
            .aria_size_of_set(rows.len())
            .aria_selected(selected)
            .when(selected && list_focused, |el| el.aria_active_descendant())
            .relative()
            .flex()
            .items_center()
            .overflow_hidden()
            .cursor_pointer()
            .on_click(cx.listener(move |view, _, window, cx| {
                view.gallery_pick(&pointer, index, row, Pick::Click(node), window, cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                    view.open_gallery_file_menu(index, row.slot, event.position, window, cx);
                    cx.stop_propagation();
                }),
            )
            .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                let _ = weak.update(cx, |view, cx| {
                    view.gallery_pick(&mount, index, row, Pick::Select(node), window, cx)
                });
            });
        if gallery.strip.is_some() {
            let caption: gpui::SharedString =
                format!("{} / {} · {title}", index + 1, rows.len()).into();
            return Some(
                option
                    .flex_none()
                    .justify_center()
                    .w(px(state::CARD))
                    .h(px(48.))
                    .rounded(px(8.))
                    .border_2()
                    .border_color(if current { t.text } else { rgba(0) })
                    .when(!current, |el| {
                        el.opacity(if selected { 1. } else { 0.55 })
                            .hover(|el| el.opacity(1.))
                    })
                    .when(ring && !current, |el| el.border_color(t.accent))
                    .tooltip(move |_, cx| {
                        gpui::AppContext::new(cx, |_| filmstrip::Caption {
                            label: caption.clone(),
                            tokens: t,
                        })
                        .into()
                    })
                    .child(self.gallery_art(
                        row,
                        glyph,
                        previews::ArtSpec {
                            width: state::CARD - 4.,
                            height: 44.,
                            radius: 6.,
                            current,
                            selected,
                        },
                        t,
                    )),
            );
        }
        let covers = rows.covers();
        let share = (current && !row.photo)
            .then(|| self.played_share())
            .flatten();
        let scale = t.ui_scale.max(1.);
        let spec = |width, height, radius| previews::ArtSpec {
            width,
            height,
            radius,
            current,
            selected,
        };
        let art = if covers {
            self.gallery_art(row, glyph, spec(116., 66., 10.), t)
                .relative()
                .children(share.map(|share| {
                    div()
                        .absolute()
                        .left_0()
                        .bottom_0()
                        .h(px(3.))
                        .w(relative(share))
                        .bg(t.accent)
                }))
        } else if row.pictured() {
            self.gallery_art(row, glyph, spec(40., 26., 5.), t)
        } else {
            self.gallery_art(row, glyph, spec(16., 16., 0.), t)
        };
        let note: Option<SharedString> = current.then(|| {
            if row.photo {
                a.label("正在查看", "Showing").into()
            } else {
                let state = self.player.state();
                let name = a.label("正在播放", "Now playing");
                match state.duration {
                    Some(total) if covers => format!(
                        "{name} · {} / {}",
                        time_label(state.position),
                        time_label(total)
                    )
                    .into(),
                    _ => name.into(),
                }
            }
        });
        let title = if covers && gallery.album.is_none() {
            super::super::home::title(std::path::Path::new(&title))
        } else {
            title
        };
        let title = if covers && note.is_none() {
            kit::ellipsis_text_lines(title, 2).line_height(px(22. * scale))
        } else {
            div()
                .flex()
                .child(kit::middle_ellipsis_title(title.into(), t.text_lg))
        };
        let text = div()
            .flex_1()
            .min_w_0()
            .flex()
            .when(covers, |el| el.flex_col().justify_center())
            .when(!covers, |el| el.items_center().gap(px(12.)))
            .child(
                title
                    .when(!covers, |el| el.flex_1().min_w_0())
                    .text_size(t.text_lg)
                    .text_color(t.text)
                    .when(current, |el| kit::strong(el, a)),
            )
            .children(note.map(|note| {
                div()
                    .flex_none()
                    .line_height(px(20. * scale))
                    .text_size(t.text_md)
                    .text_color(t.accent)
                    .truncate()
                    .child(note)
            }));
        Some(
            option
                .w_full()
                .h(px(rows.height()))
                .px(px(BLEED))
                .gap(px(if covers { 14. } else { 10. }))
                .rounded(px(10.))
                .when(selected && list_focused, |el| el.bg(t.hover))
                .when(ring, |el| el.child(kit::kb_focus_ring_overlay(t)))
                .hover(move |s| s.bg(t.hover))
                .active(move |s| s.bg(t.selected))
                .child(art)
                .child(text),
        )
    }

    fn played_share(&self) -> Option<f32> {
        let state = self.player.state();
        let total = state.duration?.as_secs_f32();
        (total > 0.).then(|| (state.position.as_secs_f32() / total).clamp(0., 1.))
    }

    /// Name of the folder that the files in the list are from.
    fn gallery_folder(&self, a: kit::Appearance) -> Option<String> {
        let gallery = &self.gallery;
        if gallery.album.is_some() {
            return Some(a.label("远端图片", "Remote photos").to_owned());
        }
        let rows = &gallery.rows;
        let row = rows.at(rows.target_row().or(rows.cursor)?)?;
        let item = self.inputs.gallery_batch().items().get(row.slot)?;
        let folder = crate::startup::file_title(item.path()?.parent()?);
        Some(folder).filter(|name| !name.is_empty())
    }

    /// Position of the file that is open among the others, for the head of the
    /// column.
    pub(in crate::ui) fn gallery_position(&self) -> Option<String> {
        let rows = &self.gallery.rows;
        let index = rows.target_row().filter(|_| rows.len() > 1)?;
        Some(format!("{} / {}", index + 1, rows.len()))
    }

    /// Only what the head of the column does not tell: files that do not
    /// belong to what is played, a filter, a running scan or a failed
    /// thumbnail.
    fn gallery_place(&self, panel: &Panel, a: kit::Appearance, cx: &Context<Self>) -> Option<Div> {
        let t = a.tokens();
        let gallery = &self.gallery;
        let rows = &gallery.rows;
        let apart = rows.target_row().is_none() && rows.len() > 0;
        let filter = (rows.filter != Filter::All).then(|| Command::Filter(rows.filter).label(a));
        let retry = self.gallery_retry_button(cx);
        let scanning = self.library_scanning();
        if !apart && filter.is_none() && retry.is_none() && !scanning && !gallery.partial {
            return None;
        }
        let words: Vec<_> = (apart.then(|| self.gallery_folder(a)).flatten().into_iter())
            .chain(filter.map(str::to_owned))
            .chain((apart || filter.is_some()).then(|| rows.len().to_string()))
            .collect();
        let words = words.join(" · ");
        Some(
            div()
                .flex_none()
                .w_full()
                .min_h(px(32.))
                .px(px(COLUMN_PAD))
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .id("gallery-place")
                        .accessibility_id("gallery-place")
                        .role(Role::Status)
                        .aria_label(words.clone())
                        .flex_1()
                        .min_w_0()
                        .child(
                            kit::ellipsis_text(words)
                                .text_size(t.text_md)
                                .text_color(t.text_dim),
                        ),
                )
                .children(retry)
                .when(gallery.partial, |el| {
                    el.child(kit::badge(a.label("部分", "Partial"), BadgeTone::Accent, t))
                })
                .when(scanning, |el| {
                    el.child(
                        kit::style_button(
                            self.gallery_control(panel, Head::Cancel, a, cx),
                            ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Xs),
                            t,
                        )
                        .flex_none()
                        .child(Command::Cancel.label(a)),
                    )
                }),
        )
    }

    fn gallery_list(
        &self,
        panel: &Panel,
        a: kit::Appearance,
        t: ThemeTokens,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let rows = &self.gallery.rows;
        let stale = self.gallery_stale();
        let scroll = self.gallery.scroll.clone();
        let mut list = listbox_frame(
            &panel.list,
            "gallery-list",
            a.label("图库项目", "Gallery items"),
            if stale { 0 } else { rows.len() },
        )
        .on_scroll(move |_, _, _| {
            // A wheel gesture supersedes a keyboard reveal in the same frame.
            scroll.0.borrow_mut().deferred_scroll_to_item = None;
        });
        if stale || rows.len() == 0 {
            let view = cx.weak_entity();
            let owner = self.gallery.mount.clone();
            let message = if stale {
                a.label("目录已变化，请重新载入", "Reload the changed directory")
            } else if self.gallery.marks.active() {
                self.gallery.marks.empty_label(a)
            } else {
                a.label("没有符合条件的项目", "No matching items")
            };
            let glyph = if stale {
                Glyph::Refresh
            } else if self.gallery.rows.filter == Filter::Photos || self.gallery.marks.active() {
                Glyph::Photo
            } else {
                Glyph::Folder
            };
            return list
                .aria_description(format!(
                    "{message}{}",
                    a.label(
                        "。F6 切换区域，Esc 收起。",
                        ". F6 moves focus. Esc closes Gallery."
                    ),
                ))
                .relative()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    gpui::canvas(
                        move |_, window, cx| previews::visible(view, owner, 0..0, window, cx),
                        |_, (), _, _| {},
                    )
                    .absolute()
                    .inset_0()
                    .size_full(),
                )
                .child(empty_list_view(glyph, message, t));
        }
        list = list.aria_description(a.label(
            "上下键移动，回车打开。F6 切换区域，Esc 收起。",
            "Use arrow keys to browse, Enter to open, F6 to move focus, Escape to close.",
        ));
        for (action, key) in [
            (AccessibleAction::ScrollUp, "pageup"),
            (AccessibleAction::ScrollDown, "pagedown"),
        ] {
            let weak = cx.weak_entity();
            let mount = self.gallery.mount.clone();
            list = list.on_a11y_action(action, move |_, window, cx| {
                let _ = weak.update(cx, |view, cx| {
                    if view.gallery_live(&mount) {
                        view.gallery_move(key, window, cx);
                    }
                });
            });
        }
        // GPUI also measures row zero when it is far offscreen. This renderer
        // only reads the granted batch and builds controls, never starts I/O.
        list.child(
            uniform_list(
                "gallery-items",
                rows.len(),
                cx.processor(|view, range: Range<usize>, window, cx| {
                    range
                        .filter_map(|index| view.gallery_option(index, window, cx))
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(&self.gallery.scroll)
            .with_decoration(scrollbar::Scrollbar {
                view: cx.weak_entity(),
                mount: self.gallery.mount.clone(),
                tokens: t,
                dragging: self.gallery.scroll_drag.is_some(),
            })
            .px(px(COLUMN_PAD - BLEED))
            .size_full(),
        )
    }

    /// The column lists what was played lately, as no files were opened.
    pub(in crate::ui) fn home_listed(&self) -> bool {
        self.at_home() && self.gallery.files() && self.gallery.rows.empty() && !self.gallery_stale()
    }

    /// What the column shows under the tab of the files.
    pub(in crate::ui) fn files_body(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let gallery = &self.gallery;
        let panel = gallery.panel.as_ref()?;
        let confirming = gallery.confirming();
        // Host-controlled confirmations never inherit a workspace theme override.
        let a = if confirming {
            self.appearance
        } else {
            self.workspace_appearance(cx)
        };
        let t = a.tokens();
        let shell = div()
            .id("gallery-panel")
            .accessibility_id("gallery-panel")
            .role(Role::Group)
            .aria_label(a.label("文件", "Files"))
            .when(gallery.partial, |el| {
                el.aria_description(a.label(
                    "部分目录未列完，仅显示已载入的项目。",
                    "Some folders are incomplete. Only loaded items are shown.",
                ))
            })
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(t.bg)
            .text_color(t.text);
        let view = gallery
            .collection
            .as_ref()
            .filter(|view| view.owned_by(self))
            .map(|view| view.render(a, cx).into_any_element())
            .or_else(|| {
                let lists = gallery.lists.view.as_ref()?;
                Some(lists.render(a, cx).into_any_element())
            });
        if confirming {
            return Some(shell.children(view).into_any_element());
        }
        if !gallery.files() {
            return Some(
                shell
                    .child(self.gallery_subview(panel, a, cx))
                    .child(div().w_full().flex_1().min_h_0().children(view))
                    .into_any_element(),
            );
        }
        if self.home_listed() {
            return Some(
                shell
                    .children(self.gallery_place(panel, a, cx))
                    .child(self.home_recent(a, cx))
                    .child(self.home_ways(panel, a, cx))
                    .into_any_element(),
            );
        }
        let moved = gallery.rows.moved.then(|| {
            let note = if gallery.rows.len() == 0 {
                a.label("原项目已移除", "The item was removed")
            } else {
                a.label(
                    "原项目已移除，已定位到附近项目",
                    "Item removed. Selected a nearby item.",
                )
            };
            div()
                .id("gallery-anchor-change")
                .role(Role::Status)
                .aria_label(note)
                .flex_none()
                .px(px(COLUMN_PAD))
                .py(px(6.))
                .text_size(t.text_md)
                .text_color(t.accent)
                .child(note)
        });
        Some(
            shell
                .children(self.gallery_place(panel, a, cx))
                .children(self.gallery_search_field(a, window, cx))
                .when(self.mark_filters_available(), |el| {
                    el.child(
                        div()
                            .flex_none()
                            .w_full()
                            .px(px(COLUMN_PAD))
                            .py(px(4.))
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .children(self.mark_controls(panel, cx)),
                    )
                })
                .children(moved)
                .child(self.gallery_list(panel, a, t, cx))
                .when(
                    gallery.rows.photo_count >= 2
                        && !gallery.slideshow_active()
                        && !self.gallery_stale(),
                    |el| el.child(self.slideshow_setup(panel, cx)),
                )
                .into_any_element(),
        )
    }

    /// Names the library or the saved lists, with the way back to the files.
    fn gallery_subview(&self, panel: &Panel, a: kit::Appearance, cx: &Context<Self>) -> Div {
        let t = a.tokens();
        let title = if self.gallery.collection.is_some() {
            Command::Collection.label(a)
        } else {
            Command::Lists.label(a)
        };
        let back = Command::Files.label(a);
        div()
            .flex_none()
            .w_full()
            .pl(px(COLUMN_PAD))
            .pr(px(12.))
            .flex()
            .items_center()
            .child(
                div()
                    .flex_1()
                    .text_size(t.text_lg)
                    .map(|el| kit::strong(el, a))
                    .child(title),
            )
            .child(
                kit::style_round_button(
                    self.gallery_control(panel, Head::Files, a, cx),
                    Glyph::Close,
                    t,
                )
                .tooltip(kit::tooltip_view(t, back, None)),
            )
    }

    fn gallery_search_field(
        &self,
        a: kit::Appearance,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let t = a.tokens();
        let search = self.gallery.search.as_ref()?;
        let field = search.read(cx);
        let draft = &field.draft;
        let blank = draft.text.is_empty() && draft.mark.is_none();
        let has_query = draft.mark.is_none() && (!blank || draft.error.is_some());
        let height = px((32. * t.ui_scale.max(1.)).round());
        if blank && self.gallery.rows.source_rows().len() < SEARCHED {
            return None;
        }
        let placeholder = a.label("搜索文件", "Search files");
        Some(
            div()
                .flex_none()
                .w_full()
                .px(px(COLUMN_PAD))
                .py(px(6.))
                .child(
                    div()
                        .id("sidebar-search-frame")
                        .w_full()
                        .min_h(height)
                        .border_1()
                        .border_color(if field.focus.is_focused(window) {
                            t.accent
                        } else {
                            rgba(0)
                        })
                        .pl(px(12.))
                        .pr(px(4.))
                        .rounded(height / 2.)
                        .bg(t.hover)
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(kit::icons::render(
                            Glyph::Search,
                            IconSize::Sm,
                            t.text_dim,
                            t,
                        ))
                        .child(
                            div()
                                .relative()
                                .flex_1()
                                .min_w_0()
                                .min_h(t.control_h_md - px(2.))
                                .when(blank, |d| {
                                    d.child(
                                        div()
                                            .absolute()
                                            .inset_0()
                                            .flex()
                                            .items_center()
                                            .text_size(t.text_md)
                                            .text_color(t.text_dim)
                                            .child(placeholder),
                                    )
                                })
                                .child(search.clone()),
                        )
                        .when(has_query, |row| {
                            row.child(kit::style_icon_button(
                                command_button(
                                    "sidebar-search-clear",
                                    a.label("清除搜索", "Clear search"),
                                    &self.gallery.search_clear,
                                    cx,
                                    Self::clear_gallery_search,
                                ),
                                Glyph::Close,
                                true,
                                false,
                                false,
                                t,
                            ))
                        }),
                ),
        )
    }

    /// The plain ways to something that was not played lately.
    fn home_ways(&self, panel: &Panel, a: kit::Appearance, cx: &Context<Self>) -> Div {
        let t = a.tokens();
        let pill = |id, label, focus, folder| {
            let button = command_button(id, label, focus, cx, move |view, window, cx| {
                view.activate_open(folder, window, cx);
            });
            kit::style_pill_button(button, t).child(label)
        };
        let library = self.library_available() && !self.library_scanning();
        kit::pill_row()
            .child(pill(
                "open",
                a.label("打开文件", "Open file"),
                &self.open_focus,
                false,
            ))
            .child(pill(
                "empty-open-folder",
                a.label("打开文件夹", "Open folder"),
                &self.empty_folder_focus,
                true,
            ))
            .when(library, |row| {
                row.children([Head::Library, Head::Lists].map(|head| {
                    kit::style_pill_button(self.gallery_control(panel, head, a, cx), t)
                        .child(CONTROLS[head as usize].label(a))
                }))
            })
    }
}
