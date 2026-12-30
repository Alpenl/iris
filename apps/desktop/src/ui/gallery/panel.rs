use super::*;
use gpui::{FontWeight, Toggled, relative};
use kit::{
    BadgeTone, ButtonSize, ButtonStyle, ButtonVariant, GHOST_GROUP, Glyph, IconSize, ThemeTokens,
};
use std::ops::Range;

impl Desktop {
    pub(in crate::ui) fn gallery_button(&self, cx: &Context<Self>) -> Stateful<Div> {
        let gallery = &self.gallery;
        let mount = gallery.mount.clone();
        let disclosure = mount.clone();
        let weak = cx.weak_entity();
        let expanded = gallery.panel.is_some();
        let action = if expanded {
            AccessibleAction::Collapse
        } else {
            AccessibleAction::Expand
        };
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let glyph = if gallery.dock.right {
            Glyph::PanelRight
        } else {
            Glyph::PanelLeft
        };
        let icon_color = if expanded { t.accent } else { t.text_muted };
        command_button(
            "gallery",
            a.label("图库侧栏", "Gallery sidebar"),
            &gallery.trigger,
            cx,
            move |view, window, cx| {
                if view.gallery.mount.same(&mount) {
                    view.toggle_directory(window, cx);
                }
            },
        )
        .group(GHOST_GROUP)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(5.))
        .h(t.icon_hit)
        .min_w(t.icon_hit)
        .px(px(6.))
        .rounded(t.r_sm)
        .cursor_pointer()
        .border_1()
        .border_color(if expanded { t.line } else { rgba(0) })
        .when(expanded, |el| el.bg(t.selected))
        .text_size(t.text_sm)
        .text_color(if expanded { t.text } else { t.text_muted })
        .hover(move |el| el.bg(t.hover).text_color(t.text))
        .active(move |el| el.bg(t.selected).text_color(t.text))
        .focus_visible(move |el| el.border_color(t.accent).bg(t.hover).text_color(t.text))
        .aria_expanded(expanded)
        .on_a11y_action(action, move |_, window, cx| {
            let _ = weak.update(cx, |view, cx| {
                if !view.gallery_enabled()
                    || !view.gallery.mount.same(&disclosure)
                    || view.gallery.panel.is_some() != expanded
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
        })
        .child(if expanded {
            kit::icons::render(glyph, IconSize::Sm, icon_color, t)
        } else {
            kit::icon_on_ghost(glyph, IconSize::Sm, icon_color, t)
        })
        .child(a.label("图库", "Gallery"))
    }

    fn gallery_control(
        &self,
        panel: &Panel,
        index: usize,
        a: kit::Appearance,
        t: ThemeTokens,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let gallery = &self.gallery;
        let command = CONTROLS[index];
        let (id, caption, label, short, spoken) = match command {
            Command::Density if gallery.rows.compact => (
                "gallery-density",
                "舒适",
                "使用舒适行高",
                "Roomy",
                "Use comfortable rows",
            ),
            Command::Density => (
                "gallery-density",
                "紧凑",
                "使用紧凑行高",
                "Tight",
                "Use compact rows",
            ),
            Command::Side if gallery.dock.right => (
                "gallery-side",
                "靠左",
                "停靠左侧",
                "Left",
                "Dock on the left",
            ),
            Command::Side => (
                "gallery-side",
                "靠右",
                "停靠右侧",
                "Right",
                "Dock on the right",
            ),
            Command::Close => (
                "gallery-close",
                "收起",
                "收起图库",
                "Close",
                "Close gallery",
            ),
            Command::Filter(Filter::All) => (
                "gallery-all",
                "全部",
                "显示全部可播放项目",
                "All",
                "Show all playable items",
            ),
            Command::Filter(Filter::Photos) => (
                "gallery-photos",
                "图片",
                "只显示图片",
                "Photos",
                "Show only photos",
            ),
            Command::Filter(Filter::Media) => (
                "gallery-media",
                "影音",
                "只显示音频与视频",
                "A/V",
                "Show audio and video",
            ),
            Command::Hover => (
                "gallery-hover",
                "悬停",
                "窗口边缘悬停展开图库",
                "Hover",
                "Show gallery on edge hover",
            ),
            Command::Add => (
                "gallery-add",
                "添加目录",
                "添加目录到媒体库",
                "Add folder",
                "Add folder to library",
            ),
            Command::Cancel => (
                "gallery-cancel",
                "取消扫描",
                "取消媒体库目录扫描",
                "Cancel scan",
                "Cancel scan of this folder",
            ),
            Command::Collection => (
                "gallery-library",
                "资料库",
                "本地收藏和失联项目",
                "Library",
                "Library, favorites and missing items",
            ),
            Command::Lists => (
                "gallery-playlists",
                "列表",
                "管理播放列表与插播",
                "Lists",
                "Lists and Play Next",
            ),
            Command::Filmstrip => (
                "gallery-filmstrip",
                "胶片条",
                "切换到胶片条",
                "Filmstrip",
                "Switch to filmstrip",
            ),
        };
        let aria = a.label(label, spoken);
        let text = a.label(caption, short);
        let mount = gallery.mount.clone();
        let base = command_button(
            id,
            aria,
            &panel.controls[index],
            cx,
            move |view, window, cx| {
                view.gallery_command(&mount, command, window, cx);
            },
        );

        match command {
            Command::Density | Command::Side | Command::Close => {
                let (glyph, selected, accent) = match command {
                    Command::Density => (Glyph::Filmstrip, !gallery.rows.compact, true),
                    Command::Side => (
                        if gallery.dock.right {
                            Glyph::PanelLeft
                        } else {
                            Glyph::PanelRight
                        },
                        false,
                        false,
                    ),
                    Command::Close => (Glyph::Close, false, false),
                    _ => unreachable!(),
                };
                kit::style_icon_button(base, glyph, true, selected, accent, false, t)
                    .tooltip(kit::tooltip_view(t, aria, None))
            }
            Command::Filter(filter) => {
                let on = gallery.rows.filter == filter;
                base.flex_none()
                    .h(px(22.))
                    .px(px(7.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(t.r_sm)
                    .border_1()
                    .cursor_pointer()
                    .text_size(t.text_xs)
                    .whitespace_nowrap()
                    .aria_toggled(if on { Toggled::True } else { Toggled::False })
                    .when(on, |el| {
                        el.bg(t.accent_tint)
                            .border_color(t.accent)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.accent)
                    })
                    .when(!on, |el| {
                        el.bg(t.bg)
                            .border_color(t.line)
                            .text_color(t.text_dim)
                            .hover(move |s| s.bg(t.hover).text_color(t.text))
                    })
                    .active(move |s| s.bg(t.selected))
                    .focus_visible(move |s| s.border_color(t.accent))
                    .child(text)
            }
            Command::Hover => {
                let on = gallery.hover;
                let glyph = if on { Glyph::PinFill } else { Glyph::Pin };
                let fg = if on { t.accent } else { t.text_dim };
                base.flex_none()
                    .h(px(22.))
                    .px(px(6.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(4.))
                    .rounded(t.r_sm)
                    .border_1()
                    .cursor_pointer()
                    .text_size(t.text_xs)
                    .whitespace_nowrap()
                    .aria_toggled(if on { Toggled::True } else { Toggled::False })
                    .tooltip(kit::tooltip_view(t, aria, None))
                    .when(on, |el| {
                        el.bg(t.accent_tint)
                            .border_color(t.accent)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.accent)
                    })
                    .when(!on, |el| {
                        el.bg(t.bg)
                            .border_color(t.line)
                            .text_color(t.text_dim)
                            .hover(move |s| s.bg(t.hover).text_color(t.text))
                    })
                    .active(move |s| s.bg(t.selected))
                    .focus_visible(move |s| s.border_color(t.accent))
                    .child(kit::icons::render_px(glyph, px(11.), fg))
                    .child(text)
            }
            Command::Add
            | Command::Cancel
            | Command::Filmstrip
            | Command::Lists
            | Command::Collection => {
                let (variant, glyph) = match command {
                    Command::Add => (ButtonVariant::Secondary, Glyph::FolderOpen),
                    Command::Cancel => (ButtonVariant::Danger, Glyph::Close),
                    Command::Filmstrip => (ButtonVariant::Secondary, Glyph::Filmstrip),
                    Command::Lists => (ButtonVariant::Secondary, Glyph::Layers),
                    Command::Collection => (ButtonVariant::Secondary, Glyph::Star),
                    _ => unreachable!(),
                };
                let danger = variant == ButtonVariant::Danger;
                let glyph_color = if danger { t.danger } else { t.text_dim };
                kit::style_button(base, ButtonStyle::new(variant, ButtonSize::Xs), t)
                    .when(danger, |el| el.group("gallery-cancel-btn"))
                    .flex_1()
                    .min_w_0()
                    .h(px(24.))
                    .px(px(6.))
                    .gap(px(4.))
                    .child(
                        kit::icons::render_px(glyph, px(12.), glyph_color).when(danger, |s| {
                            s.group_hover("gallery-cancel-btn", move |st| st.text_color(t.bg))
                        }),
                    )
                    .child(div().min_w_0().truncate().child(text))
            }
        }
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
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let media = if row.photo {
            a.label("图片", "Photo")
        } else {
            a.label("影音", "Media")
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
        let highlight = current || selected;
        let art = if rows.compact {
            if row.photo {
                self.gallery_art(
                    row,
                    previews::ArtSpec {
                        width: 24.,
                        height: 18.,
                        current,
                        selected,
                        framed: true,
                        cover: true,
                    },
                    t,
                )
            } else {
                self.gallery_art(
                    row,
                    previews::ArtSpec {
                        width: 16.,
                        height: 16.,
                        current,
                        selected,
                        framed: false,
                        cover: false,
                    },
                    t,
                )
            }
        } else {
            self.gallery_art(
                row,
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
        };
        let text_block = if rows.compact {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .when(current, |el| el.font_weight(FontWeight::MEDIUM))
                .child(kit::middle_ellipsis_title(title.into(), t.text_sm))
        } else {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .justify_center()
                .gap(px(2.))
                .child(
                    kit::ellipsis_text(title)
                        .w_full()
                        .text_size(t.text_sm)
                        .when(current, |el| el.font_weight(FontWeight::MEDIUM)),
                )
                .child(
                    div()
                        .font_family(t.font_mono)
                        .text_color(t.text_faint)
                        .text_size(t.text_xs)
                        .truncate()
                        .child(format!("{} · {media}", index + 1)),
                )
        };
        Some(
            option
                .w_full()
                .h(px(rows.height()))
                .pl(px(if rows.compact { 10. } else { 8. }))
                .pr(px(14.))
                .gap(px(8.))
                .rounded(t.r_sm)
                .when(current, |el| el.child(kit::active_accent_bar(t)))
                .when(selected && list_focused, |el| {
                    el.bg(if current { t.selected } else { t.hover })
                        .text_color(t.text)
                        .child(kit::kb_focus_ring_overlay(t))
                })
                .when(highlight && !(selected && list_focused), |el| {
                    el.bg(if current { t.selected } else { t.hover })
                        .text_color(t.text)
                })
                .when(!highlight, |el| {
                    el.text_color(t.text_muted)
                        .hover(move |s| s.bg(t.hover).text_color(t.text))
                })
                .active(move |s| s.bg(t.selected))
                .child(art)
                .child(text_block)
                .when(current, |el| {
                    el.child(kit::badge(a.label("当前", "Now"), BadgeTone::Accent, t))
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
        let mut list = div()
            .id(&panel.list)
            .track_focus(&panel.list)
            .accessibility_id("gallery-list")
            .role(Role::ListBox)
            .aria_label(a.label("图库项目", "Gallery items"))
            .aria_orientation(Orientation::Vertical)
            .aria_size_of_set(if stale { 0 } else { rows.len() })
            .w_full()
            .min_h_0()
            .flex_1()
            .overflow_hidden()
            .bg(t.surface)
            .border_1()
            .border_color(rgba(0))
            .focus_visible(move |el| el.border_color(t.accent))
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
                .child(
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
                        ),
                );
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
            .size_full(),
        )
    }

    fn gallery_panel(&self, panel: &Panel, window: &Window, cx: &Context<Self>) -> Stateful<Div> {
        let gallery = &self.gallery;
        let confirming = gallery
            .collection
            .as_ref()
            .is_some_and(collection::Collection::confirming)
            || gallery
                .lists
                .view
                .as_ref()
                .is_some_and(lists::View::confirming);
        // Host-controlled confirmations never inherit a workspace theme override.
        let a = if confirming {
            self.appearance
        } else {
            self.workspace_appearance(cx)
        };
        let t = a.tokens();
        let layout = gallery.layout(window);
        // Split the four footer buttons onto two balanced rows below 336px so
        // Chinese and English labels with icons never clip, keeping Tab order.
        let split_footer = layout.width < 336.;
        let library_tools = self.library_available() && !self.library_scanning();
        let mount = gallery.mount.clone();
        let floating_bg = if layout.mode == Mode::Side && window.is_fullscreen() {
            t.overlay
        } else {
            t.surface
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
            .w(px(layout.width))
            .bottom_0()
            .bg(floating_bg)
            .font_family(t.font_ui)
            .text_color(t.text)
            .when(layout.mode == Mode::Docked, |el| {
                el.top_0()
                    .when(gallery.dock.right, |el| {
                        el.right_0().border_l_1().border_color(t.line)
                    })
                    .when(!gallery.dock.right, |el| {
                        el.left_0().border_r_1().border_color(t.line)
                    })
            })
            .when(layout.mode == Mode::Side, |el| {
                el.top_0()
                    .shadow(t.elevation_shadow())
                    .when(gallery.dock.right, |el| {
                        el.right_0().border_l_1().border_color(t.line_strong)
                    })
                    .when(!gallery.dock.right, |el| {
                        el.left_0().border_r_1().border_color(t.line_strong)
                    })
            })
            .when(layout.mode == Mode::Bottom, |el| {
                el.left_0()
                    .h(px((f32::from(window.viewport_size().height) * 0.62)
                        .round()
                        .max(220.)))
                    .max_h(relative(1.))
                    .rounded_t(t.r_lg)
                    .border_t_1()
                    .border_color(t.line_strong)
                    .shadow(t.elevation_shadow())
            })
            .on_hover(cx.listener(move |view, hover: &bool, window, cx| {
                if !*hover
                    && view.gallery_live(&mount)
                    && !view.gallery.focused(window)
                    && view.gallery.panel.as_ref().is_some_and(|p| p.preview)
                {
                    view.hide_gallery(Hide::Close, window, cx);
                }
            }));
        if let Some(view) = &gallery.collection {
            return shell.when(view.owned_by(self), |shell| shell.child(view.render(a, cx)));
        }
        if let Some(lists) = &gallery.lists.view {
            return shell.child(lists.render(a, cx));
        }
        let header_title = if let Some(retry) = self.gallery_retry_button(cx) {
            retry.into_any_element()
        } else {
            let title = if gallery.partial {
                a.label("部分", "Partial")
            } else {
                a.label("图库", "Gallery")
            };
            div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(div().flex_none().size(px(6.)).bg(t.accent))
                .child(
                    kit::ellipsis_text(title)
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(t.text_sm)
                        .text_color(t.text),
                )
                .child(kit::badge(
                    gallery.rows.len().to_string(),
                    if gallery.partial {
                        BadgeTone::Accent
                    } else {
                        BadgeTone::Neutral
                    },
                    t,
                ))
                .into_any_element()
        };
        let has_footer =
            self.library_scanning() || self.library_available() || self.filmstrip_available();
        shell
            // Top header strip: title/count (or thumbnail retry) + Density / Dock Side / Close
            .child(
                div()
                    .flex_none()
                    .w_full()
                    .min_h(px(34.))
                    .px(px(8.))
                    .py(px(4.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .bg(t.bg)
                    .border_b_1()
                    .border_color(t.line)
                    .child(div().min_w_0().flex_1().child(header_title))
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(2.))
                            .children(
                                (0..3).map(|index| self.gallery_control(panel, index, a, t, cx)),
                            ),
                    ),
            )
            // Media filter chips (All / Photos / Media) + Edge-hover toggle
            .child(
                div()
                    .flex_none()
                    .w_full()
                    .px(px(8.))
                    .py(px(5.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(4.))
                    .bg(t.surface)
                    .border_b_1()
                    .border_color(t.line)
                    .child(
                        div().flex().items_center().gap(px(4.)).children(
                            (3..6).map(|index| self.gallery_control(panel, index, a, t, cx)),
                        ),
                    )
                    .child(self.gallery_control(panel, 6, a, t, cx)),
            )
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
            // Footer action strip (Add folder / Cancel scan, Filmstrip, Lists, Library)
            .when(has_footer, |el| {
                let index = if self.library_scanning() { 8 } else { 7 };
                el.child(
                    div()
                        .flex_none()
                        .w_full()
                        .px(px(8.))
                        .py(px(5.))
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .bg(t.bg)
                        .border_t_1()
                        .border_color(t.line)
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .when(self.library_scanning() || self.library_available(), |row| {
                                    row.child(self.gallery_control(panel, index, a, t, cx))
                                })
                                .when(self.filmstrip_available(), |row| {
                                    row.child(self.gallery_control(panel, 9, a, t, cx))
                                })
                                .when(library_tools && !split_footer, |row| {
                                    row.child(self.gallery_control(panel, 10, a, t, cx))
                                        .child(self.gallery_control(panel, 11, a, t, cx))
                                }),
                        )
                        .when(library_tools && split_footer, |footer| {
                            footer.child(
                                div()
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .child(self.gallery_control(panel, 10, a, t, cx))
                                    .child(self.gallery_control(panel, 11, a, t, cx)),
                            )
                        }),
                )
            })
            // Slideshow setup bar
            .when(
                gallery.rows.photo_count >= 2
                    && !gallery.slideshow_active()
                    && !self.gallery_stale(),
                |el| el.child(self.slideshow_setup(panel, cx)),
            )
            // Dock resize slider grip
            .when(layout.mode != Mode::Bottom, |el| {
                el.child(self.gallery_grip(panel, layout, t, cx))
            })
    }

    /// The stage and the panel are siblings. The sidebar never delivers a wheel
    /// or pointer event to the image underneath a floating drawer.
    pub(in crate::ui) fn gallery_stage(
        &self,
        stage: Div,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let gallery = &self.gallery;
        let [left, right] = gallery.insets(window);
        let body = div()
            .relative()
            .w_full()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .child(
                div()
                    .size_full()
                    .flex()
                    .pl(px(left))
                    .pr(px(right))
                    .child(stage.min_w_0()),
            );
        if let Some(strip) = &gallery.strip {
            return body.child(self.filmstrip(strip, window, cx));
        }
        if let Some(panel) = &gallery.panel {
            return body
                .child(self.gallery_panel(panel, window, cx))
                .when(gallery.dragging(), |el| {
                    el.child(self.gallery_drag_layer(cx))
                });
        }
        body.when(gallery.hover || window.is_fullscreen(), |body| {
            let mount = gallery.mount.clone();
            body.child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .w(px(4.))
                    .when(gallery.dock.right, |el| el.right_0())
                    .when(!gallery.dock.right, |el| el.left_0())
                    .on_mouse_move(
                        cx.listener(move |view, event: &MouseMoveEvent, window, cx| {
                            if !event.dragging()
                                && view.gallery.mount.same(&mount)
                                && (view.gallery.hover || window.is_fullscreen())
                            {
                                view.show_gallery(Show::Preview, window, cx);
                            }
                        }),
                    ),
            )
        })
    }
}
