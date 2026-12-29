use super::{
    COMPARE, Content, Context, Desktop, KeyDownEvent, Panel, PhotoRatingFilter, Rc, Status, Window,
    command_button,
    viewport::{Direction, Frame, Side},
};
use crate::{startup::file_title, ui::kit::Appearance};
use gpui::{
    Bounds, Div, FocusHandle, Role, ScrollHandle, canvas, div, point, prelude::*, px, relative,
    rgb, size,
};
use iris_plugin_host::culling::{ColorLabel, PhotoColorFilter};

const PAGE: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Close,
    Step(bool),
    Zoom(bool),
    Link,
    SwitchPane,
    Pan(Direction),
    Fit,
    Rate(u8),
    Replay(bool),
    Reload,
    Filter,
    Color,
    Rejects,
    Pick,
    Commit,
    Retry,
    Results,
    Back,
    Cancel,
    Page(bool),
    Restore,
    Unbind,
}

impl Action {
    fn resume_focus(self, side: Option<Side>, zoom: f32) -> Option<Self> {
        use Action::*;
        match self {
            Back => Some(Results),
            Fit => Some(Zoom(true)),
            Pan(_) if zoom == 1. => Some(Zoom(true)),
            SwitchPane if side.is_none() => Some(Link),
            Filter | Color | Rejects | Page(_) | Zoom(_) | Link | SwitchPane | Step(_) | Pan(_)
            | Reload => Some(self),
            _ => None,
        }
    }

    fn id(self) -> String {
        let name = match self {
            Self::Close => "close",
            Self::Step(false) => "previous",
            Self::Step(true) => "next",
            Self::Zoom(false) => "zoom-out",
            Self::Zoom(true) => "zoom-in",
            Self::Link => "link-zoom",
            Self::SwitchPane => "switch-pane",
            Self::Pan(Direction::Left) => "pan-left",
            Self::Pan(Direction::Right) => "pan-right",
            Self::Pan(Direction::Up) => "pan-up",
            Self::Pan(Direction::Down) => "pan-down",
            Self::Fit => "fit",
            Self::Rate(n) => return format!("photo-compare-rate-{n}"),
            Self::Replay(false) => "undo-rating",
            Self::Replay(true) => "redo-rating",
            Self::Reload => "reload",
            Self::Filter => "filter-rating",
            Self::Color => "filter-color",
            Self::Rejects => "filter-rejected",
            Self::Pick => "copy-select",
            Self::Commit => "copy-confirm",
            Self::Retry => "copy-remaining",
            Self::Results => "copy-results",
            Self::Back => "copy-results-back",
            Self::Cancel => "copy-cancel",
            Self::Page(false) => "copy-previous",
            Self::Page(true) => "copy-next",
            Self::Restore => "restore-key",
            Self::Unbind => "remove-key",
        };
        format!("photo-compare-{name}")
    }
}

pub(super) struct Controls(Vec<(Action, FocusHandle)>, ScrollHandle);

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
            ScrollHandle::new(),
        ))
    }

    fn contains(&self, action: Action) -> bool {
        self.0.iter().any(|(key, _)| *key == action)
    }

    fn focus(&self, reverse: bool, window: &mut Window, cx: &mut Context<Desktop>) {
        let count = self.0.len();
        let at = self.0.iter().position(|(_, h)| h.is_focused(window));
        let next = at.map_or(0, |i| (i + if reverse { count - 1 } else { 1 }) % count);
        self.1.scroll_to_item(next);
        window.focus(&self.0[next].1, cx);
    }
}

fn color(a: Appearance, label: ColorLabel) -> String {
    if a.english() {
        return format!("{} label", label.as_str());
    }
    let name = match label {
        ColorLabel::Red => "红",
        ColorLabel::Orange => "橙",
        ColorLabel::Yellow => "黄",
        ColorLabel::Green => "绿",
        ColorLabel::Blue => "蓝",
        ColorLabel::Purple => "紫",
        ColorLabel::Gray => "灰",
    };
    format!("{name}色标")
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
    fn visible_receipt(&self) -> Option<&super::copy::Receipt> {
        self.receipt.as_ref().filter(|_| self.reading_receipt)
    }

    fn caption(&self, action: Action, a: Appearance) -> String {
        match action {
            Action::Close => a.label("关闭", "Close"),
            Action::Step(false) => a.label("上一张", "Previous"),
            Action::Step(true) => a.label("下一张", "Next"),
            Action::Zoom(false) => a.label("缩小", "Zoom out"),
            Action::Zoom(true) => a.label("放大", "Zoom in"),
            Action::Link => match self.views.active() {
                None => a.label("分开缩放", "Unlink zoom"),
                Some(Side::Left) => a.label("按左图联动", "Link to left"),
                Some(Side::Right) => a.label("按右图联动", "Link to right"),
            },
            Action::SwitchPane => match self.views.active() {
                Some(Side::Left) => a.label("调整右图", "Adjust right"),
                _ => a.label("调整左图", "Adjust left"),
            },
            Action::Pan(Direction::Left) => a.label("向左查看", "Look left"),
            Action::Pan(Direction::Right) => a.label("向右查看", "Look right"),
            Action::Pan(Direction::Up) => a.label("向上查看", "Look up"),
            Action::Pan(Direction::Down) => a.label("向下查看", "Look down"),
            Action::Fit => match self.views.active() {
                None => a.label("适应窗口", "Fit both"),
                Some(Side::Left) => a.label("左图适窗", "Fit left"),
                Some(Side::Right) => a.label("右图适窗", "Fit right"),
            },
            Action::Replay(redo) => {
                let verb = if redo {
                    a.label("重做评分", "Redo rating")
                } else {
                    a.label("撤销评分", "Undo rating")
                };
                let record = self.last_rating.as_ref().expect("mounted rating");
                return format!(
                    "{verb} {} → {} · {}",
                    record.snapshot.value().rating(),
                    record.other,
                    record.title()
                );
            }
            Action::Rate(0) => a.label("清除评分", "Clear rating"),
            Action::Rate(n) if a.english() => {
                return if n == 1 {
                    "1 star".into()
                } else {
                    format!("{n} stars")
                };
            }
            Action::Rate(n) => return format!("{n} 星"),
            Action::Reload => a.label("重新读取", "Reload"),
            Action::Filter => {
                return match self.filter.rating {
                    PhotoRatingFilter::AtLeast(n) if a.english() => format!("Rating ≥ {n}"),
                    PhotoRatingFilter::AtLeast(n) => format!("{n} 星及以上"),
                    PhotoRatingFilter::Unrated => a.label("未评分", "Unrated").into(),
                    _ => a.label("全部评分", "All ratings").into(),
                };
            }
            Action::Color => {
                return match self.filter.color {
                    PhotoColorFilter::Any => a.label("全部色标", "All labels").into(),
                    PhotoColorFilter::Unlabelled => a.label("无色标", "No label").into(),
                    PhotoColorFilter::Label(label) => color(a, label),
                };
            }
            Action::Rejects => {
                if self.filter.hide_rejected {
                    a.label("排除弃片", "Skip rejected")
                } else {
                    a.label("含弃片", "Include rejected")
                }
            }
            Action::Pick => a.label("复制筛选结果…", "Copy matches…"),
            Action::Commit => a.label("确认新建副本", "Confirm new copies"),
            Action::Retry => a.label("核对剩余照片… R", "Review remaining… R"),
            Action::Results => a.label("查看上次复制结果", "View last copy results"),
            Action::Back => a.label("返回挑片", "Back to comparison"),
            Action::Cancel => a.label("取消复制", "Cancel copy"),
            Action::Page(false) => a.label("上一页", "Previous page"),
            Action::Page(true) => a.label("下一页", "Next page"),
            Action::Restore => a.label("恢复快捷键", "Restore shortcut"),
            Action::Unbind => a.label("撤销快捷键恢复", "Remove shortcut"),
        }
        .into()
    }

    fn images(&self, a: Appearance) -> Div {
        let [pinned, candidate] = self.views.frames(&self.album);
        let pane = |id: &'static str,
                    label: String,
                    Frame { pan, zoom }: Frame,
                    image: Option<std::sync::Arc<gpui::RenderImage>>| {
            let body = div()
                .id(id)
                .role(Role::Image)
                .accessibility_id(id)
                .aria_label(label.clone())
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .bg(rgb(0x101113))
                .when_some(image, |el, frame| {
                    el.child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, (), window, _| {
                                let source = frame.size(0);
                                let pane = [bounds.size.width, bounds.size.height].map(f32::from);
                                let pixels = [source.width.0 as f32, source.height.0 as f32];
                                let Some(([x, y], [w, h])) = pan.layout(pane, pixels, zoom) else {
                                    return;
                                };
                                let rect = Bounds {
                                    origin: bounds.origin + point(px(x), px(y)),
                                    size: size(px(w), px(h)),
                                };
                                let _ = window.paint_image(
                                    bounds,
                                    rect,
                                    Default::default(),
                                    frame,
                                    0,
                                    false,
                                );
                            },
                        )
                        .size_full(),
                    )
                });
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .flex_col()
                .gap(px(3.))
                .child(div().truncate().child(label))
                .child(body)
        };
        let left = format!(
            "{} · {}",
            a.label("锁定", "Pinned"),
            file_title(self.album.left().path())
        );
        let mut right = format!(
            "{} · {}",
            a.label("右图", "Right"),
            file_title(self.album.right().path())
        );
        if let Some(marks) = self.marks.map(|s| s.value()) {
            right.push_str(&format!(" · {} / 5", marks.rating()));
            if let Some(label) = marks.color() {
                right.push_str(&format!(" · {}", color(a, label)));
            }
            if marks.rejected() {
                right.push_str(a.label(" · 弃片", " · Rejected"));
            }
        }
        div()
            .flex()
            .flex_1()
            .min_h(px(100.))
            .gap(px(6.))
            .child(pane(
                "photo-compare-left",
                left,
                pinned,
                Some(self.left.clone()),
            ))
            .child(pane(
                "photo-compare-right",
                right,
                candidate,
                self.image.clone(),
            ))
    }
}

fn pages(actions: &mut Vec<Action>, page: usize, count: usize) {
    if page > 0 {
        actions.push(Action::Page(false));
    }
    if (page + 1) * PAGE < count {
        actions.push(Action::Page(true));
    }
}

fn result_controls(page: usize, count: usize) -> Vec<Action> {
    let mut actions = vec![Action::Back, Action::Close];
    pages(&mut actions, page, count);
    actions
}

fn files(
    dialog: gpui::Stateful<Div>,
    page: usize,
    title: &'static str,
    kind: &'static str,
    names: impl ExactSizeIterator<Item = String>,
) -> gpui::Stateful<Div> {
    let count = names.len().div_ceil(PAGE);
    let heading = format!("{title} · {} / {count}", page + 1);
    dialog
        .child(
            div()
                .id("copy-page")
                .role(Role::Status)
                .accessibility_id("photo-compare-copy-page")
                .a11y_synthetic_children(|tree| {
                    tree.parent_node().set_live(accesskit::Live::Polite)
                })
                .aria_label(heading.clone())
                .child(heading),
        )
        .children(
            names
                .skip(page * PAGE)
                .take(PAGE)
                .enumerate()
                .map(|(index, name)| {
                    div()
                        .id(("copy-file", index))
                        .role(Role::Document)
                        .accessibility_id(format!("photo-compare-{kind}-{}", page * PAGE + index))
                        .aria_label(name.clone())
                        .child(name)
                }),
        )
}

impl Desktop {
    pub(super) fn mount_culling(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use Action::*;
        let restored = self.culling_status(cx) == Status::Restored;
        let Some(panel) = self.culling.panel.as_mut() else {
            return;
        };
        let mut actions = vec![Close];
        if let Some(receipt) = panel.visible_receipt() {
            actions = result_controls(panel.page, receipt.count());
        } else if let Some(plan) = &panel.plan {
            actions.insert(0, Cancel);
            pages(&mut actions, panel.page, plan.names().len());
            actions.push(Commit);
        } else if panel.retry.is_some() {
            // A conflict never focuses a write or reuses the previous
            // confirmation. Escape returns to the full selection.
            actions.insert(0, Cancel);
            actions.push(Retry);
        } else if panel.pending.is_none() {
            if panel.album.photos().len() > 2 {
                actions.extend([Step(false), Step(true)]);
            }
            actions.extend([Zoom(false), Zoom(true), Link]);
            if panel.views.active().is_some() {
                actions.push(SwitchPane);
            }
            if panel.album.zoom() > 1. {
                actions.push(Fit);
                actions.extend(
                    [
                        Direction::Left,
                        Direction::Right,
                        Direction::Up,
                        Direction::Down,
                    ]
                    .map(Pan),
                );
            }
            actions.push(Reload);
            if panel.marks.is_some() {
                actions.extend((0..=5).map(Rate));
            }
            if panel.can_mark {
                if let Some(record) = &panel.last_rating {
                    actions.push(Replay(record.redo));
                }
                actions.extend([Filter, Color, Rejects, Pick]);
            }
            if panel.review.is_some() {
                actions.push(Restore);
            }
            if restored {
                actions.push(Unbind);
            }
        }
        if panel.receipt.is_some()
            && !panel.reading_receipt
            && panel.plan.is_none()
            && panel.pending.is_none()
        {
            // One Tab from Close (or Cancel after a partial copy).
            actions.insert(1, Results);
        }
        let prior = panel
            .controls
            .0
            .iter()
            .find(|(_, handle)| handle.is_focused(window))
            .and_then(|(key, _)| key.resume_focus(panel.views.active(), panel.album.zoom()));
        // The temporary close-only controls retire stale clicks while the worker
        // runs. Restore navigation focus afterwards, never focus a write.
        let prior = if panel.pending.is_some() {
            panel.resume_focus = prior;
            None
        } else {
            prior.or(panel.resume_focus.take())
        };
        panel.controls = Controls::new(actions, cx);
        let selected = panel
            .controls
            .0
            .iter()
            .position(|(key, _)| Some(*key) == prior)
            .unwrap_or(0);
        panel.controls.1.scroll_to_item(selected);
        window.focus(&panel.controls.0[selected].1, cx);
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
            Link => panel.views.toggle_link(&panel.album),
            SwitchPane => panel.views.switch_side(&mut panel.album),
            Zoom(increase) => {
                let was_fit = panel.album.zoom() == 1.;
                panel.album.magnify(increase);
                panel.views.pan.constrain(panel.album.zoom());
                if was_fit == (panel.album.zoom() == 1.) {
                    cx.notify();
                    return;
                }
            }
            Pan(direction) => {
                panel.views.pan.step(direction, panel.album.zoom());
                cx.notify();
                return;
            }
            Fit => panel.views.fit(&mut panel.album),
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
            Results | Back => {
                panel.reading_receipt = action == Results;
                panel.page = 0;
            }
            Cancel => {
                panel.plan = None;
                panel.retry = None;
                panel.status = "已取消复制。此前完成的副本会保留。".into();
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
            Reload | Rate(_) | Replay(_) | Pick | Retry | Commit => {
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
        let mut command = mods;
        command.shift = false;
        if command == gpui::Modifiers::secondary_key(cx) && key.key == "z" && !event.is_held {
            self.culling_action(&controls, Action::Replay(mods.shift), window, cx);
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if mods.platform || mods.alt || mods.control {
            return;
        }
        match key.key.as_str() {
            "tab" | "f6" => controls.focus(mods.shift, window, cx),
            "escape" if !event.is_held => {
                let action = if panel.reading_receipt {
                    Action::Back
                } else if panel.plan.is_some() || panel.retry.is_some() {
                    Action::Cancel
                } else {
                    Action::Close
                };
                self.culling_action(&controls, action, window, cx);
            }
            "r" if controls.contains(Action::Retry) && !mods.shift && !event.is_held => {
                self.culling_action(&controls, Action::Retry, window, cx);
            }
            "home" if !mods.shift && !event.is_held => {
                self.culling_action(&controls, Action::Fit, window, cx);
            }
            "left" | "right" | "up" | "down" if mods.shift => {
                let direction = match key.key.as_str() {
                    "left" => Direction::Left,
                    "right" => Direction::Right,
                    "up" => Direction::Up,
                    _ => Direction::Down,
                };
                self.culling_action(&controls, Action::Pan(direction), window, cx);
            }
            "left" | "right" if !event.is_held && !mods.shift => {
                let next = key.key == "right";
                let action = if panel.plan.is_some() || panel.reading_receipt {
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
        let a = self.appearance;
        let colors = a.colors();
        let mut dialog = div()
            .id(&panel.controls.0[0].1)
            .role(Role::Dialog)
            .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
            .accessibility_id("photo-compare")
            .aria_label(a.label("并排比较照片", "Compare photos"))
            .size_full()
            .flex()
            .flex_col()
            .gap(px(7.))
            .p(px(12.))
            .overflow_y_scroll()
            .bg(rgb(colors.panel))
            .text_color(rgb(colors.text))
            .text_size(px(a.metrics().text));
        if !live {
            dialog = dialog.child(a.label("照片或授权已更改。", "Photo or permissions changed."));
        } else if let Some(receipt) = panel.visible_receipt() {
            let title = a.label("上次复制结果", "Last copy results");
            dialog = files(
                dialog.aria_label(title),
                panel.page,
                title,
                "result",
                receipt.names(a.english()),
            );
        } else if let Some(plan) = &panel.plan {
            dialog = files(
                dialog,
                panel.page,
                a.label("复制前确认", "Review copies"),
                "output",
                plan.names(),
            );
        } else {
            let keys = self.keymap.recorded(COMPARE, Content::Image).join("、");
            let state = match self.culling_status(cx) {
                Status::Conflict => format!(
                    "{} · {keys}",
                    a.label("快捷键冲突，请先修改绑定", "Resolve shortcut conflict")
                ),
                Status::AwaitingConfirmation => {
                    format!("{} · {keys}", a.label("待恢复", "Awaiting confirmation"))
                }
                Status::Restored => format!("{} · {keys}", a.label("已恢复", "Restored")),
                _ => a.label("未绑定快捷键", "No shortcut").to_owned(),
            };
            let zoom = panel.album.zoom();
            let mut info = if let Some(side) = panel.views.active() {
                let [left, right] = panel.views.frames(&panel.album);
                let target = match side {
                    Side::Left => a.label("正在调整左图", "Adjusting left"),
                    Side::Right => a.label("正在调整右图", "Adjusting right"),
                };
                format!(
                    "{target} · {} {:.0}% · {} {:.0}% · {state}",
                    a.label("左图", "Left"),
                    left.zoom * 100.,
                    a.label("右图", "Right"),
                    right.zoom * 100.,
                )
            } else {
                format!(
                    "{} {:.0}% · {state}",
                    a.label("并排比较 · 同步缩放", "Compare · Linked zoom"),
                    zoom * 100.
                )
            };
            if panel.views.active() == Some(Side::Left) && panel.marks.is_some() {
                info.push_str(
                    a.label(" · 数字键给右图评分", " · Number keys rate the right photo"),
                );
            }
            if zoom > 1. {
                let [x, y] = panel.views.pan.center().map(|n| n * 100.);
                let hint = a.label(
                    "Shift + 方向键平移，Home 复位",
                    "Shift + arrows to pan, Home to fit",
                );
                info.push_str(&format!(" · {x:.0}% × {y:.0}% · {hint}"));
            }
            dialog = dialog
                .child(
                    div()
                        .id("comparison-view")
                        .role(Role::Status)
                        .accessibility_id("photo-compare-view")
                        .a11y_synthetic_children(|tree| {
                            tree.parent_node().set_live(accesskit::Live::Polite)
                        })
                        .aria_label(info.clone())
                        .child(info),
                )
                .child(panel.images(a));
        }
        if live {
            let status = panel.visible_receipt().map_or_else(
                || panel.status.clone(),
                |receipt| receipt.summary(a.english()),
            );
            dialog = dialog.child(
                div()
                    .id("comparison-status")
                    .role(Role::Status)
                    .accessibility_id("photo-compare-status")
                    .aria_label(status.clone())
                    .text_color(rgb(colors.muted))
                    .child(status),
            );
        }
        let mut buttons = div()
            .id("comparison-toolbar")
            .track_scroll(&panel.controls.1)
            .overflow_y_scroll()
            .max_h(relative(0.4))
            .flex()
            .flex_none()
            .flex_wrap()
            .gap(px(4.));
        for (action, handle) in &panel.controls.0 {
            let action = *action;
            if !live && action != Action::Close {
                continue;
            }
            let mut caption = panel.caption(action, a);
            let active = panel.views.active();
            if active.is_some() && matches!(action, Action::Step(_) | Action::Rate(_)) {
                caption = format!("{} · {caption}", a.label("右图", "Right"));
            }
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
            .border_color(rgb(colors.line))
            .cursor_pointer()
            .hover(|style| style.bg(rgb(colors.hover)))
            .focus_visible(|style| style.border_color(rgb(colors.accent)))
            .when_some(active.filter(|_| matches!(action, Action::Zoom(_) | Action::Pan(_))), |el, side| {
                el.aria_description(match side {
                    Side::Left => a.label("只调整左图", "Left photo only"),
                    Side::Right => a.label("只调整右图", "Right photo only"),
                })
            })
            .when(action == Action::Commit, |el| el.text_color(rgb(colors.accent)))
            .when(matches!(action, Action::Rate(n) if panel.marks.is_some_and(|m| m.value().rating() == n)), |el| {
                el.bg(rgb(colors.selected)).aria_description(a.label("当前值", "Current"))
            })
            .max_w_full()
            .child(div().truncate().child(match action {
                Action::Pan(Direction::Left) => "←".into(),
                Action::Pan(Direction::Right) => "→".into(),
                Action::Pan(Direction::Up) => "↑".into(),
                Action::Pan(Direction::Down) => "↓".into(),
                _ => caption,
            }));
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

#[cfg(test)]
mod tests {
    use super::{Action::*, Direction, PAGE, Side, result_controls};

    #[test]
    fn copy_results_offer_only_read_only_navigation_even_with_a_retry_waiting() {
        assert_eq!(result_controls(0, PAGE), [Back, Close]);
        assert_eq!(result_controls(0, PAGE + 1), [Back, Close, Page(true)]);
        assert_eq!(result_controls(1, 2 * PAGE), [Back, Close, Page(false)]);
        assert_eq!(
            result_controls(1, 2 * PAGE + 1),
            [Back, Close, Page(false), Page(true)]
        );
        assert_eq!(Back.resume_focus(None, 1.), Some(Results));
        assert_eq!(Results.resume_focus(None, 1.), None);
    }

    #[test]
    fn focus_after_fit_or_relink_stays_on_navigation_and_never_on_a_write() {
        let left = Some(Side::Left);
        assert_eq!(Link.resume_focus(left, 2.), Some(Link));
        assert_eq!(SwitchPane.resume_focus(left, 1.), Some(SwitchPane));
        assert_eq!(SwitchPane.resume_focus(None, 2.), Some(Link));
        assert_eq!(Fit.resume_focus(left, 1.), Some(Zoom(true)));
        let pan = Pan(Direction::Right);
        assert_eq!(pan.resume_focus(left, 1.), Some(Zoom(true)));
        assert_eq!(pan.resume_focus(left, 4.), Some(pan));
        for action in [
            Rate(0),
            Rate(5),
            Replay(false),
            Replay(true),
            Pick,
            Commit,
            Retry,
        ] {
            assert!(action.resume_focus(left, 2.).is_none());
        }
    }
}
