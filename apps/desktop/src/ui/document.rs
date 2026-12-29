//! A modal document owns one selected input and at most two independent
//! presentation clocks. Render only reads snapshots. Dropping the dialog
//! retires every reader, timer, pending delivery and retained system action.
mod policy;
mod render;
mod worker;

use super::Desktop;
use crate::{platform::pdf::MAX_INPUT_BYTES, startup};
use gpui::{
    Context, FocusHandle, KeyDownEvent, RenderImage, SharedString, Subscription, Task,
    WeakFocusHandle, Window,
};
use iris_app::{
    Phase,
    document::{DocumentError, DocumentView, LocalPdf, PageTarget, PageText},
    resources::{ReadError, ReadPurpose, ReadSource},
};
use iris_base::rt::CancelToken;
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

pub(super) struct Document {
    owner: CancelToken,
    prior: WeakFocusHandle,
    title: String,
    close: FocusHandle,
    split: FocusHandle,
    screen: FocusHandle,
    message: Option<SharedString>,
    input: Option<Input>,
    expires: Instant,
    panes: Vec<Pane>,
    opening: Option<Task<()>>,
    recheck: Option<Task<()>>,
    _activation: Subscription,
    _visibility: Subscription,
    _deadline: Option<Task<()>>,
}

#[derive(Clone)]
enum Input {
    Local(LocalPdf),
    Authorized(Arc<ReadSource>, u64),
}

impl Input {
    fn open_view(&self, expires: Instant) -> Result<DocumentView, DocumentError> {
        match self {
            Self::Local(local) => local.open_view(expires),
            Self::Authorized(source, size) => {
                let reader = source.grant(ReadPurpose::Open, 0..*size, expires)?;
                DocumentView::open(reader)
            }
        }
    }
}

struct Pane {
    view: DocumentView,
    image: Option<Arc<RenderImage>>,
    text: Option<SharedString>,
    body: FocusHandle,
    previous: FocusHandle,
    position: FocusHandle,
    next: FocusHandle,
    play: FocusHandle,
    delay: FocusHandle,
    retry: FocusHandle,
    digits: policy::Digits,
    failure: Option<(u32, &'static str)>,
    work: Option<Task<()>>,
    timer: Option<Task<()>>,
}

#[derive(Clone, Copy)]
enum Action {
    Go(PageTarget),
    Play,
    Interval,
    Tick,
}

fn message(error: DocumentError) -> &'static str {
    match error {
        DocumentError::Read(ReadError::Changed) => "文件已更改，请重新打开。",
        DocumentError::Read(ReadError::InvalidResponse) => {
            "来源未返回所选版本的准确字节范围，已停止读取。"
        }
        DocumentError::Read(ReadError::Transport) => "读取来源失败，请检查网络后重试。",
        DocumentError::Read(ReadError::Revoked | ReadError::Expired | ReadError::Denied) => {
            "读取授权已失效，请重新打开。"
        }
        DocumentError::Source => "无法读取所选文件，请检查文件是否仍在原位。",
        DocumentError::Password => "暂不支持加密 PDF，请打开未加密的副本。",
        DocumentError::NotPdf => "所选文件缺少有效的 PDF 文件头。",
        DocumentError::Size => "本页超过离线 PDF 组件的处理上限。",
        DocumentError::PageNumber => "页码超出范围。",
        DocumentError::InvalidResult => "组件返回的页面无效，请重试。",
        _ => "未能显示此页，请重试。",
    }
}

impl Drop for Document {
    fn drop(&mut self) {
        self.owner.cancel();
    }
}

impl Document {
    fn clear(&mut self, window: &mut Window, error: DocumentError) {
        self.owner.cancel();
        self._deadline = None;
        self.opening = None;
        self.recheck = None;
        self.input = None;
        for mut pane in self.panes.drain(..) {
            pane.release_image(window);
        }
        self.message = Some(message(error).into());
    }

    fn handles(&self) -> Vec<&FocusHandle> {
        let mut handles = vec![];
        for pane in &self.panes {
            handles.push(&pane.body);
            if let Some(page) = pane.view.page() {
                if page.page > 1 {
                    handles.push(&pane.previous);
                }
                handles.push(&pane.position);
                if page.page < page.count {
                    handles.push(&pane.next);
                }
                if page.count > 1 {
                    handles.extend([&pane.play, &pane.delay]);
                }
            }
            if pane.failure.is_some() {
                handles.push(&pane.retry);
            }
        }
        if self.input.is_some() {
            handles.extend([&self.split, &self.screen]);
        }
        handles.push(&self.close);
        handles
    }

    fn attach(
        &mut self,
        view: DocumentView,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) -> FocusHandle {
        let body = cx.focus_handle();
        window.focus(&body, cx);
        self.panes.push(Pane {
            view,
            body: body.clone(),
            image: None,
            text: None,
            digits: Default::default(),
            previous: cx.focus_handle(),
            position: cx.focus_handle(),
            next: cx.focus_handle(),
            play: cx.focus_handle(),
            delay: cx.focus_handle(),
            retry: cx.focus_handle(),
            work: None,
            timer: None,
            failure: None,
        });
        body
    }
}

impl Pane {
    fn release_image(&mut self, window: &mut Window) {
        if let Some(old) = self.image.take() {
            let _ = window.drop_image(old);
        }
    }

    fn schedule(&mut self, window: &mut Window, cx: &mut Context<Desktop>) {
        let Some(due) = self.view.next_turn() else {
            self.timer = None;
            return;
        };
        let wait = cx
            .background_executor()
            .timer(due.saturating_duration_since(Instant::now()));
        let target = self.body.clone();
        self.timer = Some(cx.spawn_in(window, async move |weak, cx| {
            wait.await;
            let _ = weak.update_in(cx, |host, window, cx| {
                host.document_action(&target, Action::Tick, window, cx);
            });
        }));
    }
}

impl Desktop {
    pub(super) fn open_document(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.modal_open() || self.choosing || self.player.phase() == Phase::Closed {
            return;
        }
        let expires = Instant::now() + Duration::from_secs(24 * 60 * 60);
        let reason = policy::unavailable(
            &path,
            self.mode == startup::Mode::Safe,
            self.pdf_engine.available(),
        );
        let profile = self
            .profile
            .as_ref()
            .map_or(0, |profile| profile.profile_id());
        self.present_document(
            startup::file_title(&path),
            expires,
            reason,
            move |owner| {
                worker::open(&path, profile, expires, owner)
                    .map(|(local, view)| (Input::Local(local), view))
            },
            window,
            cx,
        );
    }

    /// The caller has approved exactly this complete representation for an
    /// offline decoder. Its title, suffix and listing never authorize a read.
    pub(super) fn open_authorized_pdf(
        &mut self,
        title: String,
        source: ReadSource,
        size: u64,
        expires: Instant,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.document.is_some()
            || self.mode != startup::Mode::Normal
            || self.choosing
            || self.player.phase() == Phase::Closed
        {
            return;
        }
        let reason = (!self.pdf_engine.available()).then_some(policy::MISSING_ENGINE);
        self.present_document(
            title,
            expires,
            reason,
            move |owner| {
                if !(1..=MAX_INPUT_BYTES).contains(&size) {
                    return Err(DocumentError::Size);
                }
                source.revoke_with(owner)?;
                let input = Input::Authorized(Arc::new(source), size);
                let view = input.open_view(expires)?;
                Ok((input, view))
            },
            window,
            cx,
        );
    }

    fn present_document(
        &mut self,
        title: String,
        expires: Instant,
        reason: Option<&'static str>,
        load: impl FnOnce(&CancelToken) -> Result<(Input, DocumentView), DocumentError> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_preview(cx);
        self.cancel_speed(cx);
        self.gallery.cancel_drag(cx);
        let prior = window
            .focused(cx)
            .unwrap_or_else(|| self.focus.clone())
            .downgrade();
        let close = cx.focus_handle();
        window.focus(&close, cx);
        let owner = CancelToken::new();
        let _deadline = reason.is_none().then(|| {
            let token = owner.clone();
            let timeout = cx
                .background_executor()
                .timer(expires.saturating_duration_since(Instant::now()));
            cx.spawn_in(window, async move |weak, cx| {
                timeout.await;
                let _ = weak.update_in(cx, |host, window, cx| {
                    if let Some(doc) = &mut host.document
                        && doc.owner.same_token(&token)
                    {
                        doc.clear(window, ReadError::Expired.into());
                        window.focus(&doc.close, cx);
                        cx.notify();
                    }
                });
            })
        });
        let _visibility = cx.observe_window_visibility(window, |host, visibility, _, cx| {
            if !visibility.is_visible()
                && let Some(doc) = &mut host.document
            {
                for pane in &mut doc.panes {
                    pane.timer = None;
                    pane.view.pause();
                }
                cx.notify();
            }
        });
        // Check only the selected file on return from another application.
        // Page jobs also recheck before reading and before accepting a result.
        let _activation = cx.observe_window_activation(window, |host, window, cx| {
            if window.is_window_active()
                && let Some(doc) = &mut host.document
                && let Some(Input::Local(local)) = doc.input.clone()
            {
                let token = doc.owner.clone();
                let check = cx
                    .background_executor()
                    .spawn(async move { local.recheck() });
                doc.recheck = Some(cx.spawn_in(window, async move |weak, cx| {
                    if let Err(error @ DocumentError::Read(ReadError::Changed)) = check.await {
                        let _ = weak.update_in(cx, |host, window, cx| {
                            if let Some(doc) = &mut host.document
                                && doc.owner.same_token(&token)
                            {
                                doc.clear(window, error);
                                window.focus(&doc.close, cx);
                                cx.notify();
                            }
                        });
                    }
                }));
            }
        });
        let opening = reason.is_none().then(|| {
            let worker_owner = owner.clone();
            let work = cx
                .background_executor()
                .spawn(async move { load(&worker_owner) });
            let expected = owner.clone();
            cx.spawn_in(window, async move |weak, cx| {
                let response = work.await;
                let _ = weak.update_in(cx, |host, window, cx| {
                    host.document_loaded(&expected, response, window, cx);
                });
            })
        });
        self.document = Some(Document {
            owner,
            prior,
            title,
            close,
            split: cx.focus_handle(),
            screen: cx.focus_handle(),
            message: reason.map(Into::into),
            input: None,
            expires,
            panes: vec![],
            opening,
            recheck: None,
            _activation,
            _visibility,
            _deadline,
        });
        cx.notify();
    }

    fn document_loaded(
        &mut self,
        owner: &CancelToken,
        loaded: Result<(Input, DocumentView), DocumentError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(doc) = self
            .document
            .as_mut()
            .filter(|doc| doc.owner.same_token(owner) && doc.opening.is_some())
        else {
            return;
        };
        doc.opening = None;
        match loaded {
            Ok((input, view)) => {
                doc.message = None;
                doc.input = Some(input);
                let target = doc.attach(view, window, cx);
                self.document_action(&target, Action::Go(PageTarget::First), window, cx);
            }
            Err(error) => {
                if matches!(
                    error,
                    DocumentError::Read(
                        ReadError::Changed
                            | ReadError::Denied
                            | ReadError::Revoked
                            | ReadError::Expired
                    )
                ) {
                    doc.clear(window, error);
                    window.focus(&doc.close, cx);
                } else if error == DocumentError::Size {
                    doc.message = Some(
                        format!(
                            "文件为空或超过离线 PDF 组件的 {} MiB 限制。",
                            MAX_INPUT_BYTES >> 20
                        )
                        .into(),
                    );
                } else {
                    doc.message = Some(message(error).into());
                }
                cx.notify();
            }
        }
    }

    fn split_document(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = self.document.as_mut().filter(|doc| doc.opening.is_none()) else {
            return;
        };
        if doc.panes.len() == 2 {
            if let Some(mut right) = doc.panes.pop() {
                right.release_image(window);
            }
            window.focus(&doc.panes[0].body, cx);
        } else if let Some(input) = doc.input.clone() {
            let owner = doc.owner.clone();
            let expires = doc.expires;
            let work = cx.background_executor().spawn(async move {
                let view = input.open_view(expires)?;
                Ok((input, view))
            });
            doc.opening = Some(cx.spawn_in(window, async move |weak, cx| {
                let response = work.await;
                let _ = weak.update_in(cx, |host, window, cx| {
                    host.document_loaded(&owner, response, window, cx);
                });
            }));
        }
        cx.notify();
    }

    pub(super) fn close_document(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(mut doc) = self.document.take() {
            for pane in &mut doc.panes {
                pane.release_image(window);
            }
            let focus = doc.prior.upgrade().unwrap_or_else(|| self.focus.clone());
            window.focus(&focus, cx);
            cx.notify();
        }
    }
}

impl Desktop {
    fn document_action(
        &mut self,
        target: &FocusHandle,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(doc) = &mut self.document else {
            return;
        };
        let Some(pane) = doc.panes.iter_mut().find(|p| p.body == *target) else {
            return;
        };
        if pane.work.is_some() {
            return;
        }
        if !self.pdf_engine.available() {
            pane.timer = None;
            pane.view.pause();
            doc.message = Some(policy::MISSING_ENGINE.into());
            cx.notify();
            return;
        }
        pane.digits = Default::default();
        let now = Instant::now();
        let job = match action {
            Action::Go(to) => pane.view.request(to).map(Some),
            Action::Play if pane.view.playing() => {
                pane.view.pause();
                Ok(None)
            }
            Action::Play => pane.view.play(now),
            Action::Interval => {
                pane.view.cycle_interval(now);
                Ok(None)
            }
            Action::Tick => pane.view.tick(now),
        };
        match job {
            Ok(Some(request)) => {
                if pane.retry.is_focused(window) {
                    window.focus(&pane.body, cx);
                }
                pane.failure = None;
                pane.timer = None;
                let page = request.page();
                let engine = self.pdf_engine.clone();
                let work = cx
                    .background_executor()
                    .spawn(async move { worker::render(engine, request) });
                let body = target.clone();
                pane.work = Some(cx.spawn_in(window, async move |weak, cx| {
                    let response = work.await;
                    let _ = weak.update_in(cx, |host, window, cx| {
                        host.document_rendered(&body, page, response, window, cx);
                    });
                }));
            }
            Ok(None) => pane.schedule(window, cx),
            Err(DocumentError::PageNumber) => return,
            Err(error) => {
                doc.clear(window, error);
                window.focus(&doc.close, cx);
            }
        }
        cx.notify();
    }

    fn document_rendered(
        &mut self,
        target: &FocusHandle,
        page: u32,
        (result, image): (iris_app::document::PageResult, Option<image::RgbaImage>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(doc) = &mut self.document else {
            return;
        };
        let Some(pane) = doc.panes.iter_mut().find(|p| p.body == *target) else {
            return;
        };
        pane.work = None;
        match pane.view.commit(result) {
            Ok(()) => {
                pane.release_image(window);
                pane.image =
                    image.map(|pixels| Arc::new(RenderImage::new([image::Frame::new(pixels)])));
                pane.text = pane.view.page().and_then(|page| match &page.text {
                    PageText::Extracted(text) if !text.trim().is_empty() => {
                        Some(text.clone().into())
                    }
                    _ => None,
                });
                pane.schedule(window, cx);
            }
            Err(DocumentError::Stale) => return,
            Err(
                error @ DocumentError::Read(
                    ReadError::Changed
                    | ReadError::Revoked
                    | ReadError::Denied
                    | ReadError::Expired,
                ),
            ) => {
                doc.clear(window, error);
                window.focus(&doc.close, cx);
            }
            Err(error) => {
                let reason = if self.pdf_engine.available() {
                    message(error)
                } else {
                    policy::MISSING_ENGINE
                };
                pane.failure = Some((page, reason));
            }
        }
        cx.notify();
    }

    pub(super) fn document_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(doc) = &mut self.document else {
            return;
        };
        let key = &event.keystroke;
        let mods = key.modifiers;
        if mods.control || mods.platform || mods.alt {
            return;
        }
        let name = key.key.as_str();
        let mut action = None;
        if name == "tab" {
            let handles = doc.handles();
            let n = handles.len();
            let current = handles
                .iter()
                .position(|h| h.is_focused(window))
                .unwrap_or(n - 1);
            window.focus(
                handles[(current + if mods.shift { n - 1 } else { 1 }) % n],
                cx,
            );
            for pane in &mut doc.panes {
                pane.digits = Default::default();
            }
        } else if name == "escape" {
            if let Some(pane) = doc.panes.iter_mut().find(|p| p.digits.pending()) {
                pane.digits = Default::default();
            } else if !event.is_held {
                if window.is_fullscreen() {
                    window.toggle_fullscreen();
                } else {
                    self.close_document(window, cx);
                }
            }
        } else if !event.is_held
            && !mods.shift
            && let Some(pane) = doc
                .panes
                .iter_mut()
                .find(|pane| pane.body.is_focused(window) || pane.position.is_focused(window))
            && let Some(page) = pane.view.page()
            && pane.work.is_none()
        {
            let cmd = match name {
                "left" | "pageup" => Some(Action::Go(PageTarget::Previous)),
                "right" | "pagedown" => Some(Action::Go(PageTarget::Next)),
                "home" => Some(Action::Go(PageTarget::First)),
                "end" => Some(Action::Go(PageTarget::Last)),
                "space" if page.count > 1 => Some(Action::Play),
                "enter" if pane.digits.pending() => pane
                    .digits
                    .page(page.count)
                    .map(|n| Action::Go(PageTarget::Number(n))),
                "backspace" => {
                    pane.digits.backspace();
                    None
                }
                _ if pane.digits.push(name) => {
                    pane.view.pause();
                    pane.timer = None;
                    None
                }
                _ => return,
            };
            action = cmd.map(|cmd| (pane.body.clone(), cmd));
        } else {
            return;
        }
        if let Some((body, cmd)) = action {
            self.document_action(&body, cmd, window, cx);
        }
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
    }
}
