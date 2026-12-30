use super::*;
use gpui::{Toggled, relative};
use std::ops::Range;

pub(super) fn chrome(button: Stateful<Div>) -> Stateful<Div> {
    button
        .flex_none()
        .h(px(26.))
        .px(px(5.))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .border_1()
        .border_color(rgba(0))
        .hover(|v| v.bg(rgb(HOVER)))
        .focus_visible(|v| v.border_color(rgb(ACCENT)))
}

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
        let a = self.appearance;
        let p = a.colors();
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
        .flex_none()
        .px(px(6.))
        .py(px(3.))
        .cursor_pointer()
        .border_1()
        .border_color(rgba(0))
        .hover(|el| el.bg(rgb(p.hover)))
        .focus_visible(|el| el.border_color(rgb(p.accent)))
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
        .when(expanded, |v| v.text_color(rgb(p.accent)))
        .child(a.label("图库", "Gallery"))
    }

    fn gallery_control(&self, panel: &Panel, index: usize, cx: &Context<Self>) -> Stateful<Div> {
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
        let active = match command {
            Command::Filter(filter) => Some(gallery.rows.filter == filter),
            Command::Hover => Some(gallery.hover),
            _ => None,
        };
        let mount = gallery.mount.clone();
        chrome(command_button(
            id,
            self.appearance.label(label, spoken),
            &panel.controls[index],
            cx,
            move |view, window, cx| {
                view.gallery_command(&mount, command, window, cx);
            },
        ))
        .when_some(active, |el, on| {
            el.aria_toggled(if on { Toggled::True } else { Toggled::False })
                .when(on, |el| el.bg(rgb(HOVER)).text_color(rgb(ACCENT)))
        })
        .child(self.appearance.label(caption, short))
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
        let a = self.appearance;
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
            .when(selected && focus.is_focused(window), |el| {
                el.aria_active_descendant()
            })
            .flex()
            .items_center()
            .overflow_hidden()
            .cursor_pointer()
            .border_color(rgba(0))
            .when(selected, |el| el.bg(rgb(HOVER)).border_color(rgb(ACCENT)))
            .hover(|el| el.bg(rgb(HOVER)))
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
            return Some(
                option
                    .flex_none()
                    .justify_center()
                    .w(px(56.))
                    .h(px(38.))
                    .border_2()
                    .tooltip(move |_, cx| {
                        gpui::AppContext::new(cx, |_| filmstrip::Caption(caption.clone())).into()
                    })
                    .when(current && !selected, |el| el.border_color(rgb(SECONDARY)))
                    .child(self.gallery_art(row, current, 52., 34.)),
            );
        }
        Some(
            option
                .w_full()
                .h(px(rows.height()))
                .pl(px(8.))
                .pr(px(16.))
                .gap(px(8.))
                .border_l_2()
                .child(if rows.compact {
                    self.gallery_art(row, current, 26., 20.)
                } else {
                    self.gallery_art(row, current, 56., 38.)
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .text_color(rgb(TEXT))
                        .child(div().w_full().truncate().child(title))
                        .when(!rows.compact, |el| {
                            el.child(
                                div()
                                    .text_color(rgb(SECONDARY))
                                    .text_size(px(11.))
                                    .child(format!("{} · {media}", index + 1)),
                            )
                        }),
                )
                .when(current, |el| {
                    el.child(
                        div()
                            .flex_none()
                            .text_color(rgb(ACCENT))
                            .text_size(px(11.))
                            .child(a.label("当前", "Now")),
                    )
                }),
        )
    }

    fn gallery_list(&self, panel: &Panel, cx: &Context<Self>) -> Stateful<Div> {
        let a = self.appearance;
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
            .border_1()
            .border_color(rgba(0))
            .focus_visible(|el| el.border_color(rgb(ACCENT)))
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
            return list
                .aria_description(format!(
                    "{message}{}",
                    a.label(
                        "。F6 切换区域，Esc 收起。",
                        ". F6 moves focus. Esc closes Gallery."
                    ),
                ))
                .relative()
                .child(
                    gpui::canvas(
                        move |_, window, cx| previews::visible(view, owner, 0..0, window, cx),
                        |_, (), _, _| {},
                    )
                    .absolute()
                    .inset_0()
                    .size_full(),
                )
                .child(div().p(px(8.)).text_color(rgb(SECONDARY)).child(message));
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
            })
            .size_full(),
        )
    }

    fn gallery_panel(&self, panel: &Panel, window: &Window, cx: &Context<Self>) -> Stateful<Div> {
        let a = self.appearance;
        let gallery = &self.gallery;
        let layout = gallery.layout(window);
        // At the minimum manual width the four footer labels cannot share a
        // row. Keep both pairs reachable and preserve the keyboard order.
        let split_footer = layout.width < 272.;
        let library_tools = self.library_available() && !self.library_scanning();
        let mount = gallery.mount.clone();
        let line = || {
            div()
                .flex_none()
                .flex()
                .w_full()
                .items_center()
                .px(px(6.))
                .text_size(px(a.metrics().small.min(14.)))
                .h(px(28.))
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
            .when(layout.mode != Mode::Bottom, |el| {
                el.top_0()
                    .when(gallery.dock.right, |el| el.right_0())
                    .when(!gallery.dock.right, |el| el.left_0())
            })
            .when(layout.mode == Mode::Bottom, |el| {
                el.left_0()
                    .h(px((f32::from(window.viewport_size().height) * 0.62)
                        .round()
                        .max(220.)))
                    .max_h(relative(1.))
            })
            .bg(rgb(0x151619))
            .text_color(rgb(TEXT))
            .border_1()
            .border_color(rgb(LINE))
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
        shell
            .child(
                line()
                    // Reuse the title slot. Shrinking the viewport on a
                    // failure could evict the last row and retry it in a loop.
                    .child(div().min_w_0().flex_1().child(
                        if let Some(retry) = self.gallery_retry_button(cx) {
                            retry.into_any_element()
                        } else {
                            let title = if gallery.partial {
                                a.label("部分", "Partial")
                            } else {
                                a.label("图库", "Gallery")
                            };
                            div()
                                .w_full()
                                .truncate()
                                .child(format!("{title} {}", gallery.rows.len()))
                                .into_any_element()
                        },
                    ))
                    .children((0..3).map(|index| self.gallery_control(panel, index, cx))),
            )
            .child(
                line()
                    .justify_between()
                    .children((3..7).map(|index| self.gallery_control(panel, index, cx))),
            )
            .when(self.mark_filters_available(), |el| {
                el.child(
                    line()
                        .justify_between()
                        .children(self.mark_controls(panel, cx)),
                )
            })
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
                        .id("gallery-anchor-change")
                        .role(Role::Status)
                        .aria_label(note)
                        .text_color(rgb(SECONDARY))
                        .child(note),
                )
            })
            .child(self.gallery_list(panel, cx))
            .when(
                self.library_scanning() || self.library_available() || self.filmstrip_available(),
                |el| {
                    let index = if self.library_scanning() { 8 } else { 7 };
                    el.child(
                        line()
                            .justify_between()
                            .when(
                                self.library_scanning() || self.library_available(),
                                |line| line.child(self.gallery_control(panel, index, cx)),
                            )
                            .when(self.filmstrip_available(), |line| {
                                line.child(self.gallery_control(panel, 9, cx))
                            })
                            .when(library_tools && !split_footer, |line| {
                                line.child(self.gallery_control(panel, 10, cx))
                                    .child(self.gallery_control(panel, 11, cx))
                            }),
                    )
                },
            )
            .when(library_tools && split_footer, |el| {
                el.child(
                    line()
                        .justify_between()
                        .child(self.gallery_control(panel, 10, cx))
                        .child(self.gallery_control(panel, 11, cx)),
                )
            })
            .when(
                gallery.rows.photo_count >= 2
                    && !gallery.slideshow_active()
                    && !self.gallery_stale(),
                |el| el.child(self.slideshow_setup(panel, cx)),
            )
            .when(layout.mode != Mode::Bottom, |el| {
                el.child(self.gallery_grip(panel, layout, cx))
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
