//! A modal document owns one selected input and at most two independent
//! presentation clocks. Render only reads snapshots. Dropping the dialog
//! retires every reader, timer, pending delivery and retained system action.
mod policy;
mod render;
mod worker;

use super::Desktop;
use crate::{platform::pdf::PdfEngine, startup};
use gpui::{
    Context, FocusHandle, KeyDownEvent, RenderImage, SharedString, Subscription, Task,
    WeakFocusHandle, Window,
};
use iris_app::{
    Phase,
    document::{DocumentError, DocumentView, PageTarget, PageText},
    resources::{ReadError, ReadSource},
};
use iris_base::rt::CancelToken;
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use worker::{Input, Loaded, Open};

// Only the trusted installation service can supply this application global.
// No default installation, executable search or process startup at launch.
impl gpui::Global for PdfEngine {}

pub(super) struct Document {
    engine: Option<PdfEngine>,
    profile: Option<(u64, u64)>,
    review: Option<worker::Review>,
    approve: FocusHandle,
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
    _guard: Option<Task<()>>,
    _installation: Subscription,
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

fn invalid_authority(error: DocumentError) -> bool {
    matches!(
        error,
        DocumentError::Read(
            ReadError::Changed | ReadError::Revoked | ReadError::Denied | ReadError::Expired
        )
    )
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
    fn blocked(&self, profile: Option<(u64, u64)>, cx: &Context<Desktop>) -> Option<&'static str> {
        let engine = self.engine.as_ref()?;
        if !cx
            .try_global::<PdfEngine>()
            .is_some_and(|live| engine.current_in(live))
        {
            Some(policy::COMPONENT_CHANGED)
        } else if self.owner.is_cancelled() || self.profile != profile {
            Some(message(ReadError::Revoked.into()))
        } else if Instant::now() >= self.expires {
            Some(message(ReadError::Expired.into()))
        } else {
            None
        }
    }

    fn clear(&mut self, window: &mut Window, reason: &'static str, cx: &mut Context<Desktop>) {
        self.engine = None;
        self.review = None;
        self._guard = None;
        self.owner.cancel();
        self.opening = None;
        self.recheck = None;
        self.input = None;
        for mut pane in self.panes.drain(..) {
            pane.release_image(window);
        }
        self.message = Some(reason.into());
        window.focus(&self.close, cx);
        cx.notify();
    }

    fn start(&mut self, request: Open, window: &mut Window, cx: &mut Context<Desktop>) {
        let profile = self.profile.map_or(0, |(id, _)| id);
        let expires = self.expires;
        let owner = self.owner.clone();
        let expected = owner.clone();
        let work = cx
            .background_executor()
            .spawn(async move { request.run(profile, expires, &owner) });
        self.opening = Some(cx.spawn_in(window, async move |weak, cx| {
            let response = work.await;
            let _ = weak.update_in(cx, |host, window, cx| {
                host.document_loaded(&expected, response, window, cx);
            });
        }));
    }

    fn handles(&self) -> Vec<&FocusHandle> {
        let mut handles = vec![];
        if self.review.is_some() {
            handles.push(&self.approve);
        }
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
    fn document_profile(&self) -> Option<(u64, u64)> {
        self.profile
            .as_ref()
            .map(|profile| (profile.profile_id(), profile.session_id()))
    }

    /// The browser can show the reason before minting a selection or reading
    /// any bytes. Check again when the response reaches its owning window.
    pub(super) fn pdf_selection_error(
        title: &str,
        size: u64,
        cx: &Context<Self>,
    ) -> Option<&'static str> {
        policy::selection_error(
            title,
            size,
            cx.try_global::<PdfEngine>()
                .is_some_and(PdfEngine::available),
        )
    }

    pub(super) fn open_document(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.modal_open() || self.choosing || self.player.phase() == Phase::Closed {
            return;
        }
        let reason = policy::unavailable(
            &path,
            self.mode == startup::Mode::Safe,
            cx.try_global::<PdfEngine>()
                .is_some_and(PdfEngine::available),
        );
        self.present_document(
            startup::file_title(&path),
            Instant::now() + Duration::from_secs(24 * 60 * 60),
            reason,
            Open::ReviewLocal(path),
            window,
            cx,
        );
    }

    /// The browser has already obtained an explicit decision to read the
    /// complete selected representation. Do not reuse it for a second window.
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
        let reason = Self::pdf_selection_error(&title, size, cx);
        self.present_document(
            title,
            expires,
            reason,
            Open::Authorized(source, size),
            window,
            cx,
        );
    }

    fn present_document(
        &mut self,
        title: String,
        expires: Instant,
        reason: Option<&'static str>,
        request: Open,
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
        let binding = cx
            .try_global::<PdfEngine>()
            .filter(|_| reason.is_none())
            .and_then(|engine| Some((engine.clone(), engine.window_token()?)));
        let (engine, owner, reason) = match binding {
            Some((engine, owner)) => (Some(engine), owner, None),
            None => (
                None,
                CancelToken::new(),
                reason.or(Some(policy::MISSING_ENGINE)),
            ),
        };
        let _guard = engine.as_ref().map(|_| {
            // A removal must retire an idle page as well as an in-flight job.
            // The callback only wakes the window, never calls GPUI off-thread.
            let token = owner.clone();
            let (wake, event) = async_channel::bounded(1);
            let registration = token.register_callback(Arc::new(move || {
                let _ = wake.try_send(());
            }));
            let timeout = cx
                .background_executor()
                .timer(expires.saturating_duration_since(Instant::now()));
            cx.spawn_in(window, async move |weak, cx| {
                if let Ok(_registration) = registration {
                    let _ =
                        futures::future::select(Box::pin(timeout), Box::pin(event.recv())).await;
                }
                let _ = weak.update_in(cx, |host, window, cx| {
                    if let Some(doc) = &mut host.document
                        && doc.owner.same_token(&token)
                        && let Some(engine) = &doc.engine
                    {
                        let reason = if !engine.available() {
                            policy::COMPONENT_CHANGED
                        } else if token.is_cancelled() {
                            message(ReadError::Revoked.into())
                        } else {
                            message(ReadError::Expired.into())
                        };
                        doc.clear(window, reason, cx);
                    }
                });
            })
        });
        let _installation = cx.observe_global_in::<PdfEngine>(window, |host, window, cx| {
            host.active_document(window, cx);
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
                && let Some(doc) = host.active_document(window, cx)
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
                                doc.clear(window, message(error), cx);
                            }
                        });
                    }
                }));
            }
        });
        let mut doc = Document {
            engine,
            profile: self.document_profile(),
            review: None,
            approve: cx.focus_handle(),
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
            opening: None,
            recheck: None,
            _activation,
            _visibility,
            _guard,
            _installation,
        };
        if doc.engine.is_some() {
            doc.start(request, window, cx);
        }
        self.document = Some(doc);
        cx.notify();
    }

    fn active_document(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<&mut Document> {
        let profile = self.document_profile();
        let doc = self.document.as_mut()?;
        doc.engine.as_ref()?;
        if let Some(reason) = doc.blocked(profile, cx) {
            doc.clear(window, reason, cx);
            return None;
        }
        Some(doc)
    }

    fn approve_document(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !window.is_window_active() {
            return;
        }
        if let Some(doc) = self.active_document(window, cx)
            && let Some(review) = doc.review.take()
        {
            window.focus(&doc.close, cx);
            doc.message = None;
            doc.start(Open::Approve(review), window, cx);
            cx.notify();
        }
    }

    fn document_loaded(
        &mut self,
        owner: &CancelToken,
        loaded: Result<Loaded, DocumentError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(doc) = self
            .active_document(window, cx)
            .filter(|doc| doc.owner.same_token(owner) && doc.opening.is_some())
        else {
            return;
        };
        doc.opening = None;
        match loaded {
            Ok(Loaded::Review(review)) => {
                doc.message = Some(format!(
                    "允许离线 PDF 组件读取所选文件的全部 {} 字节？仅限本窗口，不读取同目录其他文件，不上传。关闭窗口或查看器即撤销，最长 24 小时。",
                    review.size()
                ).into());
                doc.review = Some(review);
                cx.notify();
            }
            Ok(Loaded::Ready(input, view)) => {
                doc.message = None;
                doc.input = Some(input);
                let target = doc.attach(view, window, cx);
                self.document_action(&target, Action::Go(PageTarget::First), window, cx);
            }
            Err(error) => {
                // A temporary split failure leaves the first page available.
                let reason = if error == DocumentError::Size {
                    policy::SIZE_LIMIT
                } else {
                    message(error)
                };
                if doc.input.is_none() || invalid_authority(error) {
                    doc.clear(window, reason, cx);
                } else {
                    doc.message = Some(reason.into());
                    cx.notify();
                }
            }
        }
    }

    fn split_document(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = self
            .active_document(window, cx)
            .filter(|doc| doc.opening.is_none())
        else {
            return;
        };
        if doc.panes.len() == 2 {
            if let Some(mut right) = doc.panes.pop() {
                right.release_image(window);
            }
            window.focus(&doc.panes[0].body, cx);
        } else if let Some(input) = doc.input.clone() {
            doc.start(Open::Split(input), window, cx);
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
        let Some(doc) = self.active_document(window, cx) else {
            return;
        };
        let Some(pane) = doc.panes.iter_mut().find(|p| p.body == *target) else {
            return;
        };
        if pane.work.is_some() {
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
                let Some(engine) = doc.engine.clone() else {
                    return;
                };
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
                doc.clear(window, message(error), cx);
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
        let Some(doc) = self.active_document(window, cx) else {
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
            Err(error) if invalid_authority(error) => {
                doc.clear(window, message(error), cx);
            }
            Err(error) => {
                pane.failure = Some((page, message(error)));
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
