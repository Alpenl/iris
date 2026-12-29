use super::{
    COMPARE, Content, Context, Desktop, KeyDownEvent, Panel, PhotoRatingFilter, Rc, Status, Window,
    command_button,
};
use crate::{
    startup::file_title,
    ui::{ACCENT, HOVER, LINE, SECONDARY, TEXT},
};
use gpui::{Div, FocusHandle, ObjectFit, Role, div, img, prelude::*, px, relative, rgb};
use iris_plugin_host::culling::{ColorLabel, PhotoColorFilter};

const PAGE: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Close,
    Step(bool),
    Zoom(bool),
    Rate(u8),
    Reload,
    Filter,
    Color,
    Rejects,
    Pick,
    Commit,
    Cancel,
    Page(bool),
    Restore,
    Unbind,
}

impl Action {
    fn id(self) -> String {
        let name = match self {
            Self::Close => "close",
            Self::Step(false) => "previous",
            Self::Step(true) => "next",
            Self::Zoom(false) => "zoom-out",
            Self::Zoom(true) => "zoom-in",
            Self::Rate(n) => return format!("photo-compare-rate-{n}"),
            Self::Reload => "reload",
            Self::Filter => "filter-rating",
            Self::Color => "filter-color",
            Self::Rejects => "filter-rejected",
            Self::Pick => "copy-select",
            Self::Commit => "copy-confirm",
            Self::Cancel => "copy-cancel",
            Self::Page(false) => "copy-previous",
            Self::Page(true) => "copy-next",
            Self::Restore => "restore-key",
            Self::Unbind => "remove-key",
        };
        format!("photo-compare-{name}")
    }
}

pub(super) struct Controls(Vec<(Action, FocusHandle)>);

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
        ))
    }

    fn contains(&self, action: Action) -> bool {
        self.0.iter().any(|(key, _)| *key == action)
    }

    fn focus(&self, reverse: bool, window: &mut Window, cx: &mut Context<Desktop>) {
        let count = self.0.len();
        let at = self.0.iter().position(|(_, h)| h.is_focused(window));
        let next = at.map_or(0, |i| (i + if reverse { count - 1 } else { 1 }) % count);
        window.focus(&self.0[next].1, cx);
    }
}

fn color(label: ColorLabel) -> &'static str {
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
    fn caption(&self, action: Action) -> String {
        match action {
            Action::Close => "关闭",
            Action::Step(false) => "上一张",
            Action::Step(true) => "下一张",
            Action::Zoom(false) => "缩小",
            Action::Zoom(true) => "放大",
            Action::Rate(0) => "清除评分",
            Action::Rate(n) => return format!("{n} 星"),
            Action::Reload => "重新读取",
            Action::Filter => {
                return match self.filter.rating {
                    PhotoRatingFilter::AtLeast(n) => format!("{n} 星及以上"),
                    PhotoRatingFilter::Unrated => "未评分".into(),
                    _ => "全部评分".into(),
                };
            }
            Action::Color => {
                return match self.filter.color {
                    PhotoColorFilter::Any => "全部色标".into(),
                    PhotoColorFilter::Unlabelled => "无色标".into(),
                    PhotoColorFilter::Label(label) => format!("{}色标", color(label)),
                };
            }
            Action::Rejects => {
                if self.filter.hide_rejected {
                    "排除弃片"
                } else {
                    "含弃片"
                }
            }
            Action::Pick => "复制筛选结果…",
            Action::Commit => "确认新建副本",
            Action::Cancel => "取消复制",
            Action::Page(false) => "上一页",
            Action::Page(true) => "下一页",
            Action::Restore => "恢复快捷键",
            Action::Unbind => "撤销快捷键恢复",
        }
        .into()
    }

    fn images(&self) -> Div {
        let zoom = self.album.zoom();
        let offset = relative((1. - zoom) / 2.);
        let canvas = || {
            div()
                .absolute()
                .left(offset)
                .top(offset)
                .w(relative(zoom))
                .h(relative(zoom))
        };
        let pane = |label: String, frame: Div| {
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .flex_col()
                .gap(px(3.))
                .child(div().truncate().child(label))
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .overflow_hidden()
                        .bg(rgb(0x101113))
                        .child(frame),
                )
        };
        let left = format!("锁定 · {}", file_title(self.album.left().path()));
        let mut right = format!("右图 · {}", file_title(self.album.right().path()));
        if let Some(marks) = self.marks.map(|s| s.value()) {
            right.push_str(&format!(" · {} 星", marks.rating()));
            if let Some(label) = marks.color() {
                right.push_str(&format!(" · {}色标", color(label)));
            }
            if marks.rejected() {
                right.push_str(" · 弃片");
            }
        }
        let pinned = canvas().child(
            img(self.left.clone())
                .size_full()
                .object_fit(ObjectFit::Contain),
        );
        let reference = canvas().when_some(self.image.clone(), |el, image| {
            el.child(img(image).size_full().object_fit(ObjectFit::Contain))
        });
        div()
            .flex()
            .flex_1()
            .min_h(px(80.))
            .gap(px(6.))
            .child(pane(left, pinned))
            .child(pane(right, reference))
    }
}

impl Desktop {
    pub(super) fn mount_culling(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use Action::*;
        let restored = self.culling_status(cx) == Status::Restored;
        let Some(panel) = self.culling.panel.as_mut() else {
            return;
        };
        let mut actions = vec![Close];
        if let Some(plan) = &panel.plan {
            actions.insert(0, Cancel);
            if panel.page > 0 {
                actions.push(Page(false));
            }
            if (panel.page + 1) * PAGE < plan.names().len() {
                actions.push(Page(true));
            }
            actions.push(Commit);
        } else if panel.pending.is_none() {
            if panel.album.photos().len() > 2 {
                actions.extend([Step(false), Step(true)]);
            }
            actions.extend([Zoom(false), Zoom(true), Reload]);
            if panel.marks.is_some() {
                actions.extend((0..=5).map(Rate));
            }
            if panel.can_mark {
                actions.extend([Filter, Color, Rejects, Pick]);
            }
            if panel.review.is_some() {
                actions.push(Restore);
            }
            if restored {
                actions.push(Unbind);
            }
        }
        let prior = panel
            .controls
            .0
            .iter()
            .find(|(_, handle)| handle.is_focused(window))
            .map(|(key, _)| *key)
            .filter(|key| matches!(key, Filter | Color | Rejects | Page(_)));
        panel.controls = Controls::new(actions, cx);
        let selected = panel
            .controls
            .0
            .iter()
            .find(|(key, _)| Some(*key) == prior)
            .unwrap_or(&panel.controls.0[0]);
        window.focus(&selected.1, cx);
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
            Zoom(increase) => {
                panel.album.magnify(increase);
                cx.notify();
                return;
            }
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
            Cancel => {
                panel.plan = None;
                panel.status = "已取消，未复制照片。".into();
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
            Reload | Rate(_) | Pick | Commit => {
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
        if mods.platform || mods.alt || mods.control {
            return;
        }
        match key.key.as_str() {
            "tab" | "f6" => controls.focus(mods.shift, window, cx),
            "escape" if !event.is_held => {
                let action = if panel.plan.is_some() {
                    Action::Cancel
                } else {
                    Action::Close
                };
                self.culling_action(&controls, action, window, cx);
            }
            "left" | "right" if !event.is_held && !mods.shift => {
                let next = key.key == "right";
                let action = if panel.plan.is_some() {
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
        let mut dialog = div()
            .id(&panel.controls.0[0].1)
            .role(Role::Dialog)
            .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
            .accessibility_id("photo-compare")
            .aria_label("并排比较照片")
            .size_full()
            .flex()
            .flex_col()
            .gap(px(7.))
            .p(px(12.))
            .overflow_y_scroll()
            .bg(rgb(0x191a1d))
            .text_color(rgb(TEXT))
            .text_size(px(13.));
        if !live {
            dialog = dialog.child("照片或授权已更改。");
        } else if let Some(plan) = &panel.plan {
            let names = plan.names();
            let count = names.len().div_ceil(PAGE);
            dialog = dialog
                .child(format!("复制前确认 · 第 {} / {count} 页", panel.page + 1))
                .children(
                    names
                        .skip(panel.page * PAGE)
                        .take(PAGE)
                        .map(|name| div().child(name)),
                );
        } else {
            let keys = self.keymap.recorded(COMPARE, Content::Image).join("、");
            let state = match self.culling_status(cx) {
                Status::Conflict => format!("快捷键冲突 · {keys}，请先修改绑定"),
                Status::AwaitingConfirmation => format!("待恢复 · {keys}"),
                Status::Restored => format!("已恢复 · {keys}"),
                _ => "未绑定快捷键".to_owned(),
            };
            dialog = dialog
                .child(format!(
                    "并排比较 · 同步缩放 {:.0}% · {state}",
                    panel.album.zoom() * 100.
                ))
                .child(panel.images());
        }
        if live {
            dialog = dialog.child(
                div()
                    .id("comparison-status")
                    .role(Role::Status)
                    .aria_label(panel.status.clone())
                    .text_color(rgb(SECONDARY))
                    .child(panel.status.clone()),
            );
        }
        let mut buttons = div().flex().flex_wrap().gap(px(4.));
        for (action, handle) in &panel.controls.0 {
            let action = *action;
            if !live && action != Action::Close {
                continue;
            }
            let caption = panel.caption(action);
            let mount = panel.controls.clone();
            let button = command_button(
                action.id(),
                caption.clone(),
                handle,
                cx,
                move |view, window, cx| {
                    view.culling_action(&mount, action, window, cx);
                },
            )
            .flex_none()
            .px(px(7.))
            .py(px(4.))
            .border_1()
            .border_color(rgb(LINE))
            .cursor_pointer()
            .hover(|style| style.bg(rgb(HOVER)))
            .focus_visible(|style| style.border_color(rgb(ACCENT)))
            .when(action == Action::Commit, |el| el.text_color(rgb(ACCENT)))
            .child(caption);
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
