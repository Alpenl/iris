use super::*;
use gpui::{Toggled, relative, svg};
use std::ops::Range;

const PHOTO: &[u8] = include_bytes!("../../../../../Resources/Icons/photo.svg");
const MEDIA: &[u8] = include_bytes!("../../../../../Resources/Icons/video.svg");

fn chrome(button: Stateful<Div>) -> Stateful<Div> {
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
        chrome(command_button(
            "gallery",
            "图库侧栏",
            &gallery.trigger,
            cx,
            move |view, window, cx| {
                if view.gallery.mount.same(&mount) {
                    view.toggle_directory(window, cx);
                }
            },
        ))
        .aria_expanded(gallery.panel.is_some())
        .when(gallery.panel.is_some(), |v| v.text_color(rgb(ACCENT)))
        .child("图库")
    }

    fn gallery_control(&self, panel: &Panel, index: usize, cx: &Context<Self>) -> Stateful<Div> {
        let gallery = &self.gallery;
        let command = CONTROLS[index];
        let (id, caption, label) = match command {
            Command::Density if gallery.rows.compact => ("gallery-density", "舒适", "使用舒适行高"),
            Command::Density => ("gallery-density", "紧凑", "使用紧凑行高"),
            Command::Side if gallery.dock.right => ("gallery-side", "靠左", "停靠左侧"),
            Command::Side => ("gallery-side", "靠右", "停靠右侧"),
            Command::Close => ("gallery-close", "收起", "收起图库"),
            Command::Filter(Filter::All) => ("gallery-all", "全部", "显示全部可播放项目"),
            Command::Filter(Filter::Photos) => ("gallery-photos", "图片", "只显示图片"),
            Command::Filter(Filter::Media) => ("gallery-media", "影音", "只显示音频与视频"),
            Command::Hover => ("gallery-hover", "悬停", "窗口边缘悬停展开图库"),
            Command::Add => ("gallery-add", "添加目录到媒体库", "添加目录到媒体库"),
            Command::Cancel => ("gallery-cancel", "取消扫描", "取消媒体库目录扫描"),
        };
        let active = match command {
            Command::Filter(filter) => Some(gallery.rows.filter == filter),
            Command::Hover => Some(gallery.hover),
            _ => None,
        };
        let mount = gallery.mount.clone();
        chrome(command_button(
            id,
            label,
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
        .child(caption)
    }

    fn gallery_option(
        &self,
        index: usize,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<Stateful<Div>> {
        let gallery = &self.gallery;
        let panel = gallery.panel.as_ref()?;
        let rows = &gallery.rows;
        let row = rows.at(index)?;
        let input = self.inputs.gallery_batch().items().get(row.slot)?;
        let title = crate::startup::file_title(input.path()?);
        let current = rows.target() == Some(row.slot);
        let selected = rows.cursor == Some(index);
        let media = if row.photo { "图片" } else { "影音" };
        let status = if current { "当前目标，" } else { "" };
        let label = format!("{status}{media}，{title}");
        let mount = gallery.mount.clone();
        let pointer = mount.clone();
        let weak = cx.weak_entity();
        let id = match gallery.source {
            Some(source) => format!("gallery-source-{}-{}", source.scope, row.id),
            None => format!("gallery-option-{}", row.id),
        };
        Some(
            div()
                .id(id.clone())
                .accessibility_id(id)
                .role(Role::ListBoxOption)
                .aria_label(label)
                .aria_position_in_set(index + 1)
                .aria_size_of_set(rows.len())
                .aria_selected(selected)
                .when(selected && panel.list.is_focused(window), |el| {
                    el.aria_active_descendant()
                })
                .w_full()
                .h(px(rows.height()))
                .flex()
                .items_center()
                .pl(px(8.))
                .pr(px(16.))
                .gap(px(8.))
                .overflow_hidden()
                .cursor_pointer()
                .border_l_2()
                .border_color(rgba(0))
                .when(selected, |el| el.bg(rgb(HOVER)).border_color(rgb(ACCENT)))
                .hover(|el| el.bg(rgb(HOVER)))
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.gallery_activate(&pointer, index, row, window, cx);
                }))
                .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                    let _ = weak.update(cx, |view, cx| {
                        view.gallery_activate(&mount, index, row, window, cx)
                    });
                })
                .child(
                    svg()
                        .data(if row.photo { PHOTO } else { MEDIA })
                        .size(px(if rows.compact { 14. } else { 22. }))
                        .flex_none()
                        .text_color(rgb(if current { ACCENT } else { SECONDARY })),
                )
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
                            .child("当前"),
                    )
                }),
        )
    }

    fn gallery_list(&self, panel: &Panel, cx: &Context<Self>) -> Stateful<Div> {
        let rows = &self.gallery.rows;
        let stale = self.gallery.invalid
            || self.gallery.source != self.inputs.gallery_source().map(local::Source::new);
        let scroll = self.gallery.scroll.clone();
        let mut list = div()
            .id(&panel.list)
            .track_focus(&panel.list)
            .accessibility_id("gallery-list")
            .role(Role::ListBox)
            .aria_label("图库项目")
            .aria_orientation(Orientation::Vertical)
            .aria_description("上下键移动，回车打开。F6 切换区域，Esc 收起。")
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
            return list.child(div().p(px(8.)).text_color(rgb(SECONDARY)).child(if stale {
                "目录已变化，请重新载入"
            } else {
                "没有符合条件的项目"
            }));
        }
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
        let gallery = &self.gallery;
        let layout = gallery.layout(window);
        let mount = gallery.mount.clone();
        let line = || {
            div()
                .flex_none()
                .flex()
                .w_full()
                .items_center()
                .px(px(6.))
                .h(px(28.))
        };
        div()
            .id("gallery-panel")
            .role(Role::Group)
            .aria_label("图库侧栏")
            .when(gallery.partial, |el| {
                el.aria_description("部分目录未列完，仅显示已载入的项目。")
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
            .border_1()
            .border_color(rgb(LINE))
            .on_hover(cx.listener(move |view, hover: &bool, window, cx| {
                if !*hover
                    && view.gallery_live(&mount)
                    && view
                        .gallery
                        .panel
                        .as_ref()
                        .is_some_and(|p| p.preview && !p.focused(window))
                {
                    view.hide_gallery(window, cx);
                }
            }))
            .child(
                line()
                    .child(div().min_w_0().flex_1().truncate().child(format!(
                        "{} {}",
                        if gallery.partial { "部分" } else { "图库" },
                        gallery.rows.len()
                    )))
                    .children((0..3).map(|index| self.gallery_control(panel, index, cx))),
            )
            .child(
                line()
                    .justify_between()
                    .children((3..7).map(|index| self.gallery_control(panel, index, cx))),
            )
            .when(gallery.rows.moved, |el| {
                let note = if gallery.rows.len() == 0 {
                    "原项目已移除"
                } else {
                    "原项目已移除，已定位到附近项目"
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
            .when(self.library_scanning() || self.library_available(), |el| {
                let index = if self.library_scanning() { 8 } else { 7 };
                el.child(line().child(self.gallery_control(panel, index, cx)))
            })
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
                                view.show_gallery(true, window, cx);
                            }
                        }),
                    ),
            )
        })
    }
}
