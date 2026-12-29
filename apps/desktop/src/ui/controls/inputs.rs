//! One transient selection per window. The request changes even if the
//! gesture doesn't start playback, independently of the player's LoadId.
use super::command_button;
use crate::{
    startup::{self, Selection},
    ui::{ACCENT, Desktop, HOVER, LINE},
};
use gpui::{
    Context, Div, ExternalPaths, FocusHandle, Role, Task, Window, div, prelude::*, px, rgb, rgba,
};
use iris_app::{Action, LocalBatch, OpenIntent, Phase, QueueAction};

mod navigation;
use navigation::Navigation;

const BAR_HEIGHT: f32 = 30.;

#[derive(Clone, Copy)]
enum InputAction {
    Previous,
    Next,
    Play,
}

pub(in crate::ui) struct Inputs {
    navigation: Navigation,
    revision: u64,
    pending: Option<Task<()>>,
    checking: Option<Task<()>>,
    previous: FocusHandle,
    next: FocusHandle,
    play: FocusHandle,
}

impl Inputs {
    pub(in crate::ui) fn new(cx: &Context<Desktop>) -> Self {
        let tab = |index| cx.focus_handle().tab_index(index).tab_stop(true);
        Self {
            navigation: Navigation::default(),
            revision: 0,
            pending: None,
            checking: None,
            previous: tab(8),
            next: tab(9),
            play: tab(10),
        }
    }

    pub(in crate::ui) fn request(&mut self) -> u64 {
        self.pending = None;
        self.revision += 1;
        self.revision
    }

    pub(in crate::ui) fn current(&self, request: u64) -> bool {
        self.revision == request
    }

    /// Vertical space occupied while presenting content. A failed single
    /// item can also offer a retry when no photo is mounted.
    pub(in crate::ui) fn bar_height(&self) -> f32 {
        match self.navigation.batch.items() {
            [] => 0.,
            [only] if only.intent() == OpenIntent::Play => 0.,
            _ => BAR_HEIGHT,
        }
    }

    pub(super) fn focused(&self, window: &Window) -> bool {
        [&self.previous, &self.next, &self.play]
            .iter()
            .any(|h| h.is_focused(window))
    }
}

impl Desktop {
    pub(super) fn drop_files(
        &mut self,
        files: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.modal_open() && !self.choosing && !files.paths().is_empty() {
            self.prepare_inputs(Selection::Paths(files.paths().to_vec()), window, cx);
        }
    }

    pub(in crate::ui) fn prepare_inputs(
        &mut self,
        selection: Selection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.player.phase() == Phase::Closed {
            return;
        }
        let request = self.inputs.request();
        let work = cx
            .background_executor()
            .spawn(async move { selection.prepare() });
        self.inputs.pending = Some(cx.spawn_in(window, async move |view, cx| {
            let batch = work.await;
            let _ = view.update_in(cx, |view, window, cx| {
                if view.inputs.current(request) {
                    view.accept_inputs(batch, window, cx);
                }
            });
        }));
    }

    pub(crate) fn accept_inputs(
        &mut self,
        batch: LocalBatch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.player.phase() == Phase::Closed {
            return;
        }
        if let Some(request) = self.inputs.navigation.accept(batch, &mut self.player) {
            self.queue_action(QueueAction::Open(request), window, cx);
        } else {
            if self.inputs.focused(window) {
                window.focus(&self.open_focus, cx);
            }
            cx.notify();
        }
    }

    pub(super) fn step_input(&mut self, next: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal_open() || self.choosing {
            return;
        }
        let rows = &mut self.inputs.navigation;
        let count = rows.batch.items().len();
        if count < 2 {
            return;
        }
        rows.row = (rows.row + if next { 1 } else { count - 1 }) % count;
        if self.inputs.play.is_focused(window) {
            window.focus(&self.inputs.next, cx);
        }
        cx.notify();
    }

    fn play_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal_open() || self.choosing || self.player.phase() == Phase::Closed {
            return;
        }
        if let Some(request) = self.inputs.navigation.select(&mut self.player) {
            self.inputs.request();
            self.queue_action(QueueAction::Open(request), window, cx);
        }
    }

    pub(in crate::ui) fn queue_action(
        &mut self,
        action: QueueAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let QueueAction::Open(request) = action else {
            self.perform(Action::Replay, cx);
            return;
        };
        let Some(same_album) = self.inputs.navigation.follow(&self.player, &request) else {
            return;
        };
        let id = request.id();
        // The player has already moved to a new generation. Never leave the
        // previous worker audible or its frame visible while a file check waits.
        self.prepare_request(&request, same_album, window, cx);

        // A newer folder inspection must not cancel the active load. Conversely,
        // an EOF must not discard a pending drop or file picker result.
        let work = cx.background_executor().spawn(async move {
            let ready = startup::recheck_media(request.path());
            (request, ready)
        });
        self.inputs.checking = Some(cx.spawn_in(window, async move |view, cx| {
            let (request, ready) = work.await;
            let _ = view.update_in(cx, |view, window, cx| {
                if !view.player.is_current(id) {
                    return;
                }
                if ready {
                    view.start_request(request, window, cx);
                } else {
                    view.failed(id, window, cx);
                    view.message = Some("无法读取这项媒体，请重试或选择其他文件");
                }
            });
        }));
    }

    pub(super) fn input_bar(&self, cx: &Context<Self>) -> Option<Div> {
        let rows = &self.inputs.navigation;
        let row = rows.row;
        let revision = self.inputs.revision;
        let items = rows.batch.items();
        let item = items.get(row)?;
        let can_select = rows.can_select(&self.player);
        let retry = item.intent() == OpenIntent::Play && can_select;
        if self.inputs.bar_height() == 0. && !retry {
            return None;
        }
        let title = item.path().map(startup::file_title).unwrap_or_default();
        let status = if retry {
            "打开失败".to_owned()
        } else if item.intent() == OpenIntent::Play && self.player.phase() == Phase::Opening {
            "正在打开".to_owned()
        } else {
            destination(item.intent())
        };
        let label = format!("{}/{}  {}  {}", row + 1, items.len(), status, title);
        let bar = div()
            .h(px(BAR_HEIGHT))
            .flex_none()
            .flex()
            .items_center()
            .px(px(8.))
            .gap(px(6.))
            .border_b_1()
            .border_color(rgb(LINE))
            .child(
                div()
                    .id("input-status")
                    .role(Role::Status)
                    .accessibility_id("input-status")
                    .aria_label(label.clone())
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .child(label),
            );
        let button = |action| {
            let (id, text, focus) = match action {
                InputAction::Previous => ("input-previous", "上一项", &self.inputs.previous),
                InputAction::Next => ("input-next", "下一项", &self.inputs.next),
                InputAction::Play => (
                    "input-play",
                    if retry { "重试" } else { "播放" },
                    &self.inputs.play,
                ),
            };
            command_button(id, text, focus, cx, move |view, window, cx| {
                if !view.inputs.current(revision) || view.inputs.navigation.row != row {
                    return;
                }
                match action {
                    InputAction::Previous => view.step_input(false, window, cx),
                    InputAction::Next => view.step_input(true, window, cx),
                    InputAction::Play => view.play_input(window, cx),
                }
            })
            .flex_none()
            .cursor_pointer()
            .border_1()
            .border_color(rgba(0))
            .px(px(5.))
            .hover(|s| s.bg(rgb(HOVER)))
            .focus_visible(|s| s.border_color(rgb(ACCENT)))
            .child(text)
        };
        Some(
            bar.when(items.len() > 1, |bar| {
                bar.child(button(InputAction::Previous))
                    .child(button(InputAction::Next))
            })
            .when(can_select, |bar| bar.child(button(InputAction::Play))),
        )
    }
}

fn destination(intent: OpenIntent) -> String {
    match intent {
        OpenIntent::Play => "已选媒体",
        OpenIntent::Media => "待选媒体",
        OpenIntent::Image => "待选图片",
        OpenIntent::Subtitle { media: None } => "字幕 · 未匹配唯一媒体",
        OpenIntent::Subtitle { media: Some(row) } => {
            return format!("字幕 · 匹配第 {} 项，尚未加载", row + 1);
        }
        OpenIntent::Document => "文档 · 需要查看器",
        OpenIntent::Package => "插件包 · 未安装",
        OpenIntent::Directory { truncated: true } => "文件夹 · 仅列出部分文件",
        OpenIntent::Directory { truncated: false } => "文件夹 · 仅当前层",
        OpenIntent::Unknown => "暂无可用查看器",
        OpenIntent::Unreadable => "无法读取，请选择本地文件",
    }
    .to_owned()
}
