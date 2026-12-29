use super::{Action, Desktop, Pane, policy};
use crate::{
    platform::{TITLE_HEIGHT, TITLE_INSET},
    ui::{ACCENT, HOVER, LINE, SECONDARY, TEXT, controls::command_button},
};
use accesskit::ActionData;
use gpui::{
    AccessibleAction, Context, Div, FocusHandle, MouseButton, MouseDownEvent, ObjectFit, Role,
    ScrollEvent, Stateful, TouchPhase, Window, div, img, prelude::*, px, relative, rgb, rgba,
};
use iris_app::document::PageTarget;

fn button(
    id: String,
    label: String,
    focus: &FocusHandle,
    cx: &Context<Desktop>,
    invoke: impl Fn(&mut Desktop, &mut Window, &mut Context<Desktop>) + Clone + 'static,
) -> Stateful<Div> {
    command_button(id, label.clone(), focus, cx, invoke)
        .flex_none()
        .px(px(5.))
        .py(px(3.))
        .border_1()
        .border_color(rgba(0))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(HOVER)))
        .focus_visible(|s| s.border_color(rgb(ACCENT)))
        .child(label)
}

impl Pane {
    fn position(
        &self,
        side: &str,
        page: u32,
        count: u32,
        cx: &Context<Desktop>,
    ) -> impl IntoElement + use<> {
        let focus = self.position.clone();
        let mut position = div()
            .id(&self.position)
            .track_focus(&self.position)
            .accessibility_id(format!("pdf-{side}-position"))
            .role(Role::Slider)
            .aria_label("页码")
            .aria_description(format!("第 {page} 页，共 {count} 页。输入页码后按回车。"))
            .aria_numeric_value(f64::from(page))
            .aria_min_numeric_value(1.)
            .aria_max_numeric_value(f64::from(count))
            .aria_numeric_value_step(1.)
            .relative()
            .px(px(6.))
            .py(px(3.))
            .border_1()
            .border_color(rgba(0))
            .focus_visible(|s| s.border_color(rgb(ACCENT)))
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                window.focus(&focus, cx)
            })
            .child(format!("{page} / {count}"))
            .child(
                div()
                    .absolute()
                    .left_0()
                    .bottom_0()
                    .h(px(2.))
                    .w(relative(page as f32 / count as f32))
                    .bg(rgb(ACCENT)),
            );
        for kind in [
            AccessibleAction::Increment,
            AccessibleAction::Decrement,
            AccessibleAction::SetValue,
        ] {
            let owner = cx.weak_entity();
            let target = self.body.clone();
            position = position.on_a11y_action(kind, move |data, window, cx| {
                let page = match (kind, data) {
                    (AccessibleAction::Increment, _) => PageTarget::Next,
                    (AccessibleAction::Decrement, _) => PageTarget::Previous,
                    (_, Some(ActionData::NumericValue(value))) => {
                        let Some(number) = policy::page_value(*value, count) else {
                            return;
                        };
                        PageTarget::Number(number)
                    }
                    _ => return,
                };
                let _ = owner.update(cx, |host, cx| {
                    host.document_action(&target, Action::Go(page), window, cx)
                });
            });
        }
        position
    }

    fn panel(&self, index: usize, total: usize, cx: &Context<Desktop>) -> impl IntoElement + use<> {
        let (side, name) = if index == 0 {
            ("left", "左侧")
        } else {
            ("right", "右侧")
        };
        let page = self.view.page();
        let control =
            |id: &str, label: String, focus: &FocusHandle, command: Action, enabled: bool| {
                let body = self.body.clone();
                let enabled = enabled && self.work.is_none();
                button(
                    format!("pdf-{side}-{id}"),
                    label,
                    focus,
                    cx,
                    move |host, window, cx| {
                        if enabled {
                            host.document_action(&body, command, window, cx);
                        }
                    },
                )
                .when(!enabled, |b| {
                    b.opacity(0.5)
                        .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                })
            };
        let label = page.map_or_else(
            || "PDF".to_owned(),
            |page| format!("第 {} 页，共 {} 页", page.page, page.count),
        );
        let label = if total == 2 {
            format!("{name}，{label}")
        } else {
            label
        };
        let status = if self.work.is_some() {
            Some("正在显示页面…".into())
        } else if self.digits.pending()
            && let Some(page) = page
        {
            Some(self.digits.hint(page.count))
        } else if let Some((number, reason)) = self.failure {
            Some(format!("第 {number} 页 · {reason}"))
        } else {
            (page.is_some() && self.text.is_none())
                .then(|| "本页无可读文本，未启用 OCR。".to_owned())
        };
        let body = self.body.clone();
        let wheel = body.clone();
        let stage = div()
            .id(&self.body)
            .track_focus(&self.body)
            .role(Role::Document)
            .accessibility_id(format!("pdf-{side}-page"))
            .aria_label(label)
            .aria_description(
                "左右键翻页，Home 到首页，End 到末页。输入页码后按回车，空格切换演示。",
            )
            .when_some(page.and(self.text.clone()), |area, text| {
                area.aria_value(text)
            })
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .bg(rgb(0x08090b))
            .border_1()
            .border_color(rgba(0))
            .focus_visible(|s| s.border_color(rgb(ACCENT)))
            .when_some(page.and(self.image.clone()), |stage, image| {
                stage.child(img(image).size_full().object_fit(ObjectFit::Contain))
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |host, event: &MouseDownEvent, window, cx| {
                    if !host
                        .document
                        .as_ref()
                        .is_some_and(|doc| doc.panes.iter().any(|p| p.body == body))
                    {
                        return;
                    }
                    let focused = body.is_focused(window);
                    window.focus(&body, cx);
                    if focused && event.click_count == 1 {
                        let width = f32::from(window.viewport_size().width) / total as f32;
                        let previous = f32::from(event.position.x) < width * (index as f32 + 0.5);
                        let turn = if previous {
                            PageTarget::Previous
                        } else {
                            PageTarget::Next
                        };
                        host.document_action(&body, Action::Go(turn), window, cx);
                    }
                }),
            )
            .on_scroll(cx.listener(move |host, event: &ScrollEvent, window, cx| {
                let delta = f32::from(event.delta.pixel_delta(px(20.)).y);
                if event.touch_phase == TouchPhase::Cancelled
                    || event.control
                    || event.platform
                    || event.shift
                    || !delta.is_finite()
                    || delta.abs() < 10.
                {
                    return;
                }
                let turn = if delta > 0. {
                    PageTarget::Previous
                } else {
                    PageTarget::Next
                };
                host.document_action(&wheel, Action::Go(turn), window, cx);
                cx.stop_propagation();
            }));
        let toolbar = div()
            .flex()
            .flex_wrap()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(px(4.))
            .py(px(4.))
            .when_some(page, |bar, page| {
                let play = if self.view.playing() {
                    "暂停"
                } else {
                    "演示"
                };
                let interval = format!("{} 秒", self.view.interval().as_secs());
                bar.child(control(
                    "previous",
                    "上页".into(),
                    &self.previous,
                    Action::Go(PageTarget::Previous),
                    page.page > 1,
                ))
                .child(self.position(side, page.page, page.count, cx))
                .child(control(
                    "next",
                    "下页".into(),
                    &self.next,
                    Action::Go(PageTarget::Next),
                    page.page < page.count,
                ))
                .child(control(
                    "play",
                    play.into(),
                    &self.play,
                    Action::Play,
                    page.count > 1,
                ))
                .child(
                    control(
                        "interval",
                        interval,
                        &self.delay,
                        Action::Interval,
                        page.count > 1,
                    )
                    .aria_description("切换自动翻页间隔"),
                )
            })
            .when_some(self.failure, |bar, (number, _)| {
                bar.child(control(
                    "retry",
                    "重试".into(),
                    &self.retry,
                    Action::Go(PageTarget::Number(number)),
                    true,
                ))
            });
        div()
            .id(if index == 0 { "pdf-left" } else { "pdf-right" })
            .role(Role::Group)
            .aria_label(if total == 2 { name } else { "PDF" })
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .when(index > 0, |v| v.border_l_1().border_color(rgb(LINE)))
            .child(stage)
            .when_some(status, |v, text| {
                v.child(
                    div()
                        .id(if index == 0 {
                            "pdf-left-status"
                        } else {
                            "pdf-right-status"
                        })
                        .role(Role::Status)
                        .accessibility_id(format!("pdf-{side}-status"))
                        .aria_label(text.clone())
                        .text_color(rgb(SECONDARY))
                        .px(px(8.))
                        .child(text),
                )
            })
            .child(toolbar)
    }
}

impl Desktop {
    pub(in crate::ui) fn document_overlay(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let doc = self.document.as_ref()?;
        let action =
            |id: &str,
             label: &str,
             focus: &FocusHandle,
             invoke: fn(&mut Desktop, &mut Window, &mut Context<Desktop>)| {
                let owner = doc.owner.clone();
                button(
                    id.to_owned(),
                    label.to_owned(),
                    focus,
                    cx,
                    move |host, window, cx| {
                        if host
                            .document
                            .as_ref()
                            .is_some_and(|doc| doc.owner.same_token(&owner))
                        {
                            invoke(host, window, cx);
                        }
                    },
                )
            };
        let header = div()
            .flex()
            .items_center()
            .flex_none()
            .gap(px(8.))
            .pl(px(TITLE_INSET))
            .pr(px(8.))
            .h(px(TITLE_HEIGHT))
            .bg(rgb(0x101113))
            .border_b_1()
            .border_color(rgb(LINE))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(doc.title.clone())
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move()),
            )
            .when(doc.review.is_some(), |v| {
                let confirm = action(
                    "pdf-approve",
                    "允许读取此 PDF",
                    &doc.approve,
                    Self::approve_document,
                );
                v.child(confirm.when_some(doc.message.clone(), |button, review| {
                    button.aria_description(review)
                }))
            })
            .when(doc.input.is_some(), |v| {
                let split = if doc.panes.len() == 2 {
                    "单视图"
                } else {
                    "双视图"
                };
                let screen = if window.is_fullscreen() {
                    "退出全屏"
                } else {
                    "全屏"
                };
                v.child(action("pdf-split", split, &doc.split, Self::split_document))
                    .child(action("pdf-screen", screen, &doc.screen, |_, window, _| {
                        window.toggle_fullscreen()
                    }))
            })
            .child(action(
                "pdf-close",
                "关闭",
                &doc.close,
                Self::close_document,
            ));
        let notice = if doc.opening.is_some() {
            Some("正在打开文档…".into())
        } else {
            doc.message.clone()
        };
        Some(
            div()
                .id(&doc.close)
                .role(Role::Dialog)
                .accessibility_id("document-viewer")
                .aria_label(format!("文档查看器，{}", doc.title))
                .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .flex_col()
                .bg(rgb(0x151619))
                .text_color(rgb(TEXT))
                .child(header)
                .when_some(notice, |v, text| {
                    v.child(
                        div()
                            .id("document-message")
                            .role(Role::Status)
                            .aria_label(text.clone())
                            .px(px(16.))
                            .py(px(12.))
                            .text_color(rgb(SECONDARY))
                            .child(text),
                    )
                })
                .child(
                    div().flex().flex_1().min_h_0().children(
                        doc.panes
                            .iter()
                            .enumerate()
                            .map(|(i, pane)| pane.panel(i, doc.panes.len(), cx)),
                    ),
                ),
        )
    }
}
