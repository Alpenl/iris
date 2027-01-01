use super::*;
use gpui::{AnyElement, FontWeight, relative};
use kit::{BadgeTone, ButtonSize, ButtonStyle, ButtonVariant, Glyph, IconSize, ThemeTokens};
use std::ops::Range;

/// Where every row of the sidebar starts, inside the list's own 1px border.
pub(super) const INSET: f32 = 11.;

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
    t: ThemeTokens,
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
        .bg(t.surface)
        .border_1()
        .border_color(rgba(0))
        .focus_visible(move |el| el.border_color(t.accent))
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
        .px(px(10.))
        .py(px(5.))
        .bg(t.bg)
        .border_t_1()
        .border_color(t.line)
        .text_size(t.text_xs)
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

pub(super) fn subview_footer_bar(t: ThemeTokens) -> Div {
    div()
        .flex_none()
        .w_full()
        .px(px(8.))
        .py(px(6.))
        .flex()
        .flex_wrap()
        .gap(px(4.))
        .bg(t.bg)
        .border_t_1()
        .border_color(t.line)
}

impl Desktop {
    pub(in crate::ui) fn gallery_button(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let gallery = &self.gallery;
        let mount = gallery.mount.clone();
        let disclosure = mount.clone();
        let weak = cx.weak_entity();
        let expanded = gallery.beside(window);
        let action = if expanded {
            AccessibleAction::Collapse
        } else {
            AccessibleAction::Expand
        };
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let glyph = if gallery.right {
            Glyph::PanelRight
        } else {
            Glyph::PanelLeft
        };
        let label = a.label("图库侧栏", "Gallery sidebar");
        let hint = self
            .keymap
            .keys(
                iris_app::shortcuts::Command::ToggleDirectory,
                self.shortcut_content(),
            )
            .into_iter()
            .next()
            .map(Into::into);
        let button = command_button(
            "gallery",
            label,
            &gallery.trigger,
            cx,
            move |view, window, cx| {
                if view.gallery.mount.same(&mount) {
                    view.toggle_directory(window, cx);
                }
            },
        )
        .aria_expanded(expanded)
        .on_a11y_action(action, move |_, window, cx| {
            let _ = weak.update(cx, |view, cx| {
                if !view.gallery_enabled()
                    || !view.gallery.mount.same(&disclosure)
                    || view.gallery.beside(window) != expanded
                {
                    return;
                }
                if expanded {
                    // Collapsing a hover preview must not pin it open.
                    view.hide_gallery(Hide::Close, window, cx);
                } else {
                    view.toggle_directory(window, cx);
                }
            });
        });
        kit::style_title_button(button, glyph, expanded, t)
            .tooltip(kit::tooltip_view(t, label, hint))
    }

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
            let border_color = if selected {
                t.accent
            } else if current {
                t.text_muted
            } else {
                t.line
            };
            let hover_border = if selected { t.accent } else { t.text_dim };
            return Some(
                option
                    .flex_none()
                    .justify_center()
                    .w(px(56.))
                    .h(px(38.))
                    .rounded(t.r_sm)
                    .bg(t.bg)
                    .border(px(if selected || current { 2. } else { 1. }))
                    .border_color(border_color)
                    .hover(move |el| el.border_color(hover_border))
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
                            width: 52.,
                            height: 34.,
                            current,
                            selected,
                            framed: false,
                            cover: true,
                        },
                        t,
                    )),
            );
        }
        let covers = rows.covers();
        let played = (current && !row.photo)
            .then(|| self.played_share())
            .flatten();
        let progress = |share| {
            div()
                .absolute()
                .left_0()
                .bottom_0()
                .h(px(2.))
                .w(relative(share))
                .bg(t.accent)
        };
        let art = if covers {
            self.gallery_art(
                row,
                glyph,
                previews::ArtSpec {
                    width: 56.,
                    height: 38.,
                    current,
                    selected,
                    framed: true,
                    cover: true,
                },
                t,
            )
            .relative()
            .children(played.map(progress))
        } else {
            self.gallery_art(
                row,
                glyph,
                previews::ArtSpec {
                    width: if row.pictured() { 24. } else { 16. },
                    height: if row.pictured() { 18. } else { 16. },
                    current,
                    selected,
                    framed: row.pictured(),
                    cover: row.pictured(),
                },
                t,
            )
        };
        let text_block = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(2.))
            .child(
                div()
                    .flex()
                    .when(current, |el| el.font_weight(FontWeight::MEDIUM))
                    .child(kit::middle_ellipsis_title(title.into(), t.text_sm)),
            )
            .when(covers && current, |el| {
                el.child(
                    div()
                        .text_color(t.accent)
                        .text_size(t.text_xs)
                        .truncate()
                        .child(if row.photo {
                            a.label("正在查看", "Showing")
                        } else {
                            a.label("正在播放", "Now playing")
                        }),
                )
            });
        Some(
            option
                .w_full()
                .h(px(rows.height()))
                .px(px(INSET - 4.))
                .gap(px(8.))
                .rounded(t.r_sm)
                .when(current || selected, |el| {
                    el.bg(if current { t.selected } else { t.hover })
                        .text_color(t.text)
                })
                .when(ring, |el| el.child(kit::kb_focus_ring_overlay(t)))
                .when(!current && !selected, |el| {
                    el.text_color(t.text_muted)
                        .hover(move |s| s.bg(t.hover).text_color(t.text))
                })
                .active(move |s| s.bg(t.selected))
                .child(art)
                .child(text_block)
                .children(played.filter(|_| !covers).map(progress)),
        )
    }

    fn played_share(&self) -> Option<f32> {
        let state = self.player.state();
        let total = state.duration?.as_secs_f32();
        (total > 0.).then(|| (state.position.as_secs_f32() / total).clamp(0., 1.))
    }

    /// Where these files come from and how far through them playback is. A
    /// failed thumbnail and a running scan take the same line.
    fn gallery_place(&self, panel: &Panel, a: kit::Appearance, cx: &Context<Self>) -> Div {
        let t = a.tokens();
        let gallery = &self.gallery;
        let rows = &gallery.rows;
        let folder = if gallery.album.is_some() {
            a.label("远端图片", "Remote photos").to_owned()
        } else {
            rows.target_row()
                .or(rows.cursor)
                .and_then(|index| {
                    let item = self
                        .inputs
                        .gallery_batch()
                        .items()
                        .get(rows.at(index)?.slot)?;
                    Some(crate::startup::file_title(item.path()?.parent()?))
                })
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| a.label("没有打开文件", "No files open").to_owned())
        };
        let name = match rows.filter {
            Filter::All => folder,
            filter => format!("{folder} · {}", Command::Filter(filter).label(a)),
        };
        let count = match rows.target_row() {
            Some(index) => format!("{} / {}", index + 1, rows.len()),
            None => rows.len().to_string(),
        };
        let left = if let Some(retry) = self.gallery_retry_button(cx) {
            retry.into_any_element()
        } else {
            kit::ellipsis_text(name.clone())
                .text_size(t.text_sm)
                .text_color(t.text_dim)
                .into_any_element()
        };
        div()
            .flex_none()
            .w_full()
            .min_h(px(28.))
            .px(px(INSET + 1.))
            .flex()
            .items_center()
            .gap(px(6.))
            .child(div().flex_1().min_w_0().child(left))
            .when(gallery.partial, |el| {
                el.child(kit::badge(a.label("部分", "Partial"), BadgeTone::Accent, t))
            })
            .when(self.library_scanning(), |el| {
                el.child(
                    kit::style_button(
                        self.gallery_control(panel, Head::Cancel, a, cx),
                        ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Xs),
                        t,
                    )
                    .flex_none()
                    .child(Command::Cancel.label(a)),
                )
            })
            .child(
                div()
                    .id("gallery-place")
                    .accessibility_id("gallery-place")
                    .role(Role::Status)
                    .aria_label(format!("{name} · {count}"))
                    .flex_none()
                    .font_family(t.font_mono)
                    .text_size(t.text_xs)
                    .text_color(t.text_dim)
                    .child(count),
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
            t,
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
            .px(px(4.))
            .size_full(),
        )
    }

    fn gallery_panel(
        &self,
        panel: &Panel,
        seat: Seat,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let gallery = &self.gallery;
        let confirming = gallery.confirming();
        // Host-controlled confirmations never inherit a workspace theme override.
        let a = if confirming {
            self.appearance
        } else {
            self.workspace_appearance(cx)
        };
        let t = a.tokens();
        let over = seat.form == Form::Over;
        let mount = gallery.mount.clone();
        // The title bar lies on the picture here, not above this panel.
        let top = px(self.floating_header(window));
        let floating_bg = if over && gallery.unframed(window) {
            t.overlay
        } else {
            t.sidebar_bg
        };
        let shell = div()
            .id("gallery-panel")
            .role(Role::Group)
            .aria_label(a.label("图库侧栏", "Gallery sidebar"))
            .when(gallery.partial, |el| {
                el.aria_description(a.label(
                    "部分目录未列完，仅显示已载入的项目。",
                    "Some folders are incomplete. Only loaded items are shown.",
                ))
            })
            .absolute()
            .occlude()
            .overflow_hidden()
            .flex()
            .flex_col()
            .w(px(seat.width))
            .bottom(px(self.panel_clearance(FILES, window)))
            .bg(floating_bg)
            .font_family(t.font_ui)
            .text_color(t.text)
            .top(top)
            .when(gallery.right, |el| el.right_0().border_l_1())
            .when(!gallery.right, |el| el.left_0().border_r_1())
            .border_color(if over { t.line_strong } else { t.line })
            .when(over, |el| el.shadow(t.elevation_shadow()))
            .on_hover(cx.listener(move |view, hover: &bool, window, cx| {
                if !*hover
                    && view.gallery_live(&mount)
                    && !view.gallery.any_focused(window, cx)
                    && view.gallery.panel.as_ref().is_some_and(|p| p.preview)
                {
                    view.hide_gallery(Hide::Close, window, cx);
                }
            }));
        if confirming {
            return shell
                .when_some(gallery.collection.as_ref(), |shell, view| {
                    shell.when(view.owned_by(self), |shell| shell.child(view.render(a, cx)))
                })
                .when_some(gallery.lists.view.as_ref(), |shell, lists| {
                    shell.child(lists.render(a, cx))
                });
        }
        let shell = shell.child(self.gallery_header(panel, seat.width, a, cx));
        let page = || div().w_full().flex_1().min_h_0();
        if let Some(view) = &gallery.collection {
            return shell.when(view.owned_by(self), |shell| {
                shell.child(page().child(view.render(a, cx)))
            });
        }
        if let Some(lists) = &gallery.lists.view {
            return shell.child(page().child(lists.render(a, cx)));
        }
        shell
            .child(self.gallery_place(panel, a, cx))
            .when_some(self.gallery.search.as_ref(), |el, search| {
                let has_query = !self.gallery.search_query.is_empty();
                let show_placeholder = {
                    let draft = &search.read(cx).draft;
                    draft.text.is_empty() && draft.mark.is_none()
                };
                el.child(
                    div()
                        .id("sidebar-search-input")
                        .accessibility_id("sidebar-search-input")
                        .flex_none()
                        .w_full()
                        .px(px(8.))
                        .pb(px(6.))
                        .child(
                            div()
                                .w_full()
                                .h(px(26.))
                                .px(px(7.))
                                .rounded(t.r_sm)
                                .bg(t.bg)
                                .border_1()
                                .border_color(t.line)
                                .flex()
                                .items_center()
                                .gap(px(5.))
                                .child(kit::icons::render(
                                    Glyph::Search,
                                    IconSize::Sm,
                                    t.text_faint,
                                    t,
                                ))
                                .child(
                                    div()
                                        .relative()
                                        .flex_1()
                                        .min_w_0()
                                        .h(px(24.))
                                        .overflow_hidden()
                                        .when(show_placeholder, |d| {
                                            d.child(
                                                div()
                                                    .absolute()
                                                    .top_0()
                                                    .bottom_0()
                                                    .left_0()
                                                    .right_0()
                                                    .flex()
                                                    .items_center()
                                                    .text_size(t.text_sm)
                                                    .text_color(t.text_dim)
                                                    .child(
                                                        a.label("筛选文件或列表", "Filter files"),
                                                    ),
                                            )
                                        })
                                        .child(search.clone()),
                                )
                                .when(has_query, |row| {
                                    row.child(kit::style_icon_button(
                                        command_button(
                                            "sidebar-search-clear",
                                            a.label("清除筛选", "Clear filter"),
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
            })
            // Photo mark filter chips (Rating / Color / Rejection)
            .when(self.mark_filters_available(), |el| {
                el.child(
                    div()
                        .flex_none()
                        .w_full()
                        .px(px(8.))
                        .py(px(4.))
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .bg(t.bg)
                        .border_b_1()
                        .border_color(t.line)
                        .children(self.mark_controls(panel, cx)),
                )
            })
            // Anchor-changed notification banner
            .when(gallery.rows.moved, |el| {
                let note = if gallery.rows.len() == 0 {
                    a.label("原项目已移除", "The item was removed")
                } else {
                    a.label(
                        "原项目已移除，已定位到附近项目",
                        "Item removed. Selected a nearby item.",
                    )
                };
                el.child(
                    div()
                        .flex_none()
                        .w_full()
                        .px(px(8.))
                        .py(px(4.))
                        .bg(t.surface)
                        .border_b_1()
                        .border_color(t.line)
                        .child(
                            div()
                                .id("gallery-anchor-change")
                                .role(Role::Status)
                                .aria_label(note)
                                .w_full()
                                .px(px(8.))
                                .py(px(4.))
                                .rounded(t.r_sm)
                                .bg(t.accent_tint)
                                .border_1()
                                .border_color(t.accent)
                                .text_size(t.text_xs)
                                .text_color(t.text)
                                .child(note),
                        ),
                )
            })
            // Main virtualized item list
            .child(self.gallery_list(panel, a, t, cx))
            // Slideshow setup bar
            .when(
                gallery.rows.photo_count >= 2
                    && !gallery.slideshow_active()
                    && !self.gallery_stale(),
                |el| el.child(self.slideshow_setup(panel, cx)),
            )
            .child(self.gallery_grip(panel, seat, t, cx))
    }

    /// The stage and the panels are siblings. A panel never delivers a wheel or
    /// pointer event to the image underneath it. With room of its own it runs
    /// the full height beside the stage and its dock. On the picture it covers
    /// the stage only, so the dock stays reachable.
    pub(in crate::ui) fn gallery_stage(
        &self,
        content: Stateful<Div>,
        stage: Div,
        dock: Option<AnyElement>,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let docked = self.gallery.insets(window) != [0.; 2];
        let (beside, below) = if docked { (dock, None) } else { (None, dock) };
        content
            .child(self.gallery_body(stage, beside, window, cx))
            .children(below)
    }

    fn gallery_body(
        &self,
        stage: Div,
        dock: Option<AnyElement>,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let gallery = &self.gallery;
        let [left, right] = gallery.insets(window);
        let seats = gallery.seats(window);
        let notes = seats[TOOLS].and_then(|seat| self.notes_panel(seat, window, cx));
        let body = div()
            .relative()
            .w_full()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .child(
                div().size_full().flex().pl(px(left)).pr(px(right)).child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .flex()
                        .flex_col()
                        .child(stage)
                        .children(dock),
                ),
            )
            .children(self.sides_scrim(window, cx))
            .children(notes);
        if let Some(strip) = &gallery.strip {
            return body.child(self.filmstrip(strip, window, cx));
        }
        if let Some((panel, seat)) = gallery.panel.as_ref().zip(seats[FILES]) {
            return body
                .child(self.gallery_panel(panel, seat, window, cx))
                .when(gallery.dragging(), |el| {
                    el.child(self.gallery_drag_layer(cx))
                });
        }
        let reveal = gallery.panel.is_none() && (gallery.hover || window.is_fullscreen());
        // The list has the keyboard before the window is wide enough to draw
        // it. Keys pressed meanwhile would reach nothing without this.
        let list = gallery.panel.as_ref().map(|panel| &panel.list);
        body.when_some(list, |body, list| body.child(div().track_focus(list)))
            .when(reveal, |body| {
                let mount = gallery.mount.clone();
                body.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .w(px(4.))
                        .when(gallery.right, |el| el.right_0())
                        .when(!gallery.right, |el| el.left_0())
                        .on_mouse_move(cx.listener(
                            move |view, event: &MouseMoveEvent, window, cx| {
                                if !event.dragging()
                                    && view.gallery.mount.same(&mount)
                                    && (view.gallery.hover || window.is_fullscreen())
                                {
                                    view.show_gallery(Show::Preview, window, cx);
                                }
                            },
                        )),
                )
            })
    }

    /// Takes the press that puts away a panel lying on the picture for want of
    /// room. Panels that a wide picture carries stay until their button is used.
    fn sides_scrim(&self, window: &Window, cx: &Context<Self>) -> Option<Stateful<Div>> {
        let gallery = &self.gallery;
        let pinned = gallery.wanted();
        let panel = [FILES, TOOLS].into_iter().find(|panel| {
            pinned[*panel].is_some()
                && gallery.seats(window)[*panel].is_some_and(|seat| seat.form == Form::Over)
                && (!gallery.unframed(window) || gallery.over_dock(*panel, window))
        })?;
        let [left, right] = gallery.insets(window);
        Some(
            div()
                .id("sides-scrim")
                .absolute()
                .top_0()
                .left(px(left))
                .right(px(right))
                .bottom(px(self.panel_clearance(panel, window)))
                .occlude()
                .on_click(cx.listener(|view, _, window, cx| view.leave_sides(window, cx))),
        )
    }
}
