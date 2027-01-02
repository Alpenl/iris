//! A modal PDF document owns one plugin-authorized selected input and at most
//! two independent presentation clocks. Render only reads snapshots. Dropping
//! the dialog or revoking the authorizing viewer plugin retires every reader,
//! timer, pending delivery, in-flight worker, and retained system action.
mod policy;
mod render;
mod worker;

use super::{Desktop, PluginLease};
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
use iris_base::rt::{CancelCallbackRegistration, CancelToken};
use std::{sync::Arc, time::Instant};
use worker::{Input, Open};

impl gpui::Global for PdfEngine {}

pub(super) struct Document {
    engine: Option<PdfEngine>,
    lease: Option<PluginLease>,
    profile: Option<(u64, u64)>,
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
    _visibility: Subscription,
    _guard: Option<Task<()>>,
    _installation: Option<Subscription>,
    _plugin: Option<Subscription>,
    _source_revoke: Option<CancelCallbackRegistration>,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FocusedControl {
    Other,
    Previous,
    Next,
    PlayOrDelay,
    Retry,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FocusFallback {
    Keep,
    Position,
    Body,
}

fn focus_after_commit(
    focused: FocusedControl,
    page: Option<(u32, u32)>,
    has_failure: bool,
) -> FocusFallback {
    match (focused, page) {
        (FocusedControl::Previous, Some((p, _))) if p <= 1 => FocusFallback::Position,
        (FocusedControl::Next, Some((p, count))) if p >= count => FocusFallback::Position,
        (FocusedControl::PlayOrDelay, Some((_, count))) if count <= 1 => FocusFallback::Body,
        (FocusedControl::Previous | FocusedControl::Next | FocusedControl::PlayOrDelay, None) => {
            FocusFallback::Body
        }
        (FocusedControl::Retry, _) if !has_failure => FocusFallback::Body,
        _ => FocusFallback::Keep,
    }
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

pub(in crate::ui) fn lease_requires_revoke(
    lease: Option<&PluginLease>,
    profile: Option<(u64, u64)>,
    center: &super::plugins::PluginCenter,
) -> bool {
    lease.is_some_and(|lease| profile != Some(lease.profile) || !center.viewer_lease_current(lease))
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

    #[must_use]
    fn retire_runtime(&mut self, mut window: Option<&mut Window>) -> Option<PluginLease> {
        self.engine = None;
        self._guard = None;
        self._installation = None;
        self._plugin = None;
        self._source_revoke = None;
        self.owner.cancel();
        self.opening = None;
        self.input = None;
        for mut pane in self.panes.drain(..) {
            if let Some(w) = window.as_deref_mut() {
                pane.release_image(w);
            }
        }
        self.lease.take()
    }

    fn start(&mut self, request: Open, window: &mut Window, cx: &mut Context<Desktop>) {
        let profile = self.profile.map_or(0, |(id, _)| id);
        let (expires, owner) = (self.expires, self.owner.clone());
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
        let mut handles = Vec::with_capacity(self.panes.len() * 6 + 3);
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

    fn has_focus(&self, window: &Window) -> bool {
        [
            &self.body,
            &self.previous,
            &self.position,
            &self.next,
            &self.play,
            &self.delay,
            &self.retry,
        ]
        .into_iter()
        .any(|h| h.is_focused(window))
    }

    fn reconcile_focus(&self, window: &mut Window, cx: &mut Context<Desktop>) {
        let focused = if self.previous.is_focused(window) {
            FocusedControl::Previous
        } else if self.next.is_focused(window) {
            FocusedControl::Next
        } else if self.play.is_focused(window) || self.delay.is_focused(window) {
            FocusedControl::PlayOrDelay
        } else if self.retry.is_focused(window) {
            FocusedControl::Retry
        } else {
            FocusedControl::Other
        };
        match focus_after_commit(
            focused,
            self.view.page().map(|p| (p.page, p.count)),
            self.failure.is_some(),
        ) {
            FocusFallback::Keep => {}
            FocusFallback::Position => window.focus(&self.position, cx),
            FocusFallback::Body => window.focus(&self.body, cx),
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

pub(super) struct PluginPdfOpen {
    pub lease: PluginLease,
    pub title: String,
    pub source: Arc<ReadSource>,
    pub size: u64,
    pub expires: Instant,
}

impl Desktop {
    fn document_profile(&self) -> Option<(u64, u64)> {
        self.profile
            .as_ref()
            .map(|p| (p.profile_id(), p.session_id()))
    }

    fn release_plugin_lease(&self, lease: &PluginLease, cx: &mut Context<Self>) {
        self.plugin_center.update(cx, |center, cx| {
            if center.release_viewer_lease(lease) {
                cx.notify();
            }
        });
    }

    fn reject_plugin_pdf(
        &mut self,
        lease: &PluginLease,
        source: &ReadSource,
        owner: Option<&CancelToken>,
        reason: Option<&'static str>,
        cx: &mut Context<Self>,
    ) {
        if let Some(token) = owner {
            token.cancel();
        }
        self.release_plugin_lease(lease, cx);
        source.revoke_all();
        if let Some(reason) = reason {
            self.message = Some(reason);
            cx.notify();
        }
    }

    fn clear_document(
        &mut self,
        window: &mut Window,
        reason: &'static str,
        cx: &mut Context<Self>,
    ) {
        let lease = {
            let Some(doc) = &mut self.document else {
                return;
            };
            let lease = doc.retire_runtime(Some(window));
            doc.message = Some(reason.into());
            window.focus(&doc.close, cx);
            cx.notify();
            lease
        };
        if let Some(lease) = lease {
            self.release_plugin_lease(&lease, cx);
        }
    }

    fn tear_down_document(
        &mut self,
        mut window: Option<&mut Window>,
        reason: Option<&'static str>,
        cx: &mut Context<Self>,
    ) {
        let Some(mut doc) = self.document.take() else {
            return;
        };
        if let Some(lease) = doc.retire_runtime(window.as_deref_mut()) {
            self.release_plugin_lease(&lease, cx);
        }
        if let Some(window) = window {
            window.focus(
                &doc.prior.upgrade().unwrap_or_else(|| self.focus.clone()),
                cx,
            );
            if let Some(reason) = reason {
                self.message = Some(reason);
            }
            cx.notify();
        }
    }

    pub(super) fn open_plugin_pdf(
        &mut self,
        mut open: PluginPdfOpen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let fail = |s: &mut Self,
                    owner: Option<&CancelToken>,
                    msg: Option<&'static str>,
                    cx: &mut Context<Self>| {
            s.reject_plugin_pdf(&open.lease, &open.source, owner, msg, cx);
        };
        if self.document.is_some()
            || self.mode != startup::Mode::Normal
            || self.choosing
            || self.player.phase() == Phase::Closed
        {
            return fail(self, None, None, cx);
        }
        if self.document_profile() != Some(open.lease.profile)
            || !self
                .plugin_center
                .read(cx)
                .viewer_lease_current(&open.lease)
        {
            return fail(self, None, Some(policy::PLUGIN_REVOKED), cx);
        }
        if let Some(reason) = policy::selection_error(&open.title, open.size, true) {
            return fail(self, None, Some(reason), cx);
        }
        if !cx
            .try_global::<PdfEngine>()
            .is_some_and(PdfEngine::available)
        {
            let discovered = crate::platform::pdf::discover_installed();
            if discovered.available() {
                cx.set_global(discovered);
            }
        }
        let Some((engine, owner)) = cx
            .try_global::<PdfEngine>()
            .and_then(|e| Some((e.clone(), e.window_token()?)))
        else {
            return fail(self, None, Some(policy::MISSING_ENGINE), cx);
        };
        open.expires = open.expires.min(open.lease.expires);
        let source_token = owner.clone();
        let source_revoke = (Instant::now() < open.expires
            && open.source.revoke_with(&owner).is_ok())
        .then(|| {
            open.source
                .on_revoke(move || {
                    source_token.cancel();
                })
                .ok()
        })
        .flatten();
        let Some(source_revoke) = source_revoke else {
            return fail(
                self,
                Some(&owner),
                Some(message(ReadError::Revoked.into())),
                cx,
            );
        };
        self.present_plugin_document(open, engine, owner, source_revoke, window, cx);
    }

    fn present_plugin_document(
        &mut self,
        open: PluginPdfOpen,
        engine: PdfEngine,
        owner: CancelToken,
        source_revoke: CancelCallbackRegistration,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let PluginPdfOpen {
            lease,
            title,
            source,
            size,
            expires,
        } = open;
        self.cancel_preview(cx);
        self.cancel_speed(cx);
        self.gallery.cancel_drag(cx);
        let prior = window
            .focused(cx)
            .unwrap_or_else(|| self.focus.clone())
            .downgrade();
        let close = cx.focus_handle();
        window.focus(&close, cx);
        let token = owner.clone();
        let (wake, event) = async_channel::bounded(1);
        let reg = token.register_callback(Arc::new(move || {
            let _ = wake.try_send(());
        }));
        let timeout = cx
            .background_executor()
            .timer(expires.saturating_duration_since(Instant::now()));
        let _guard = Some(cx.spawn_in(window, async move |weak, cx| {
            if let Ok(_reg) = reg {
                let _ = futures::future::select(Box::pin(timeout), Box::pin(event.recv())).await;
            }
            let _ = weak.update_in(cx, |host, window, cx| {
                if !host
                    .document
                    .as_ref()
                    .is_some_and(|doc| doc.owner.same_token(&token))
                {
                    return;
                }
                if !host.document.as_ref().is_some_and(|d| {
                    d.lease
                        .as_ref()
                        .is_some_and(|l| host.plugin_center.read(cx).viewer_lease_current(l))
                }) {
                    return host.revoke_document(policy::PLUGIN_REVOKED, window, cx);
                }
                let reason = host.document.as_ref().and_then(|doc| {
                    let eng = doc.engine.as_ref()?;
                    Some(if !eng.available() {
                        policy::COMPONENT_CHANGED
                    } else if token.is_cancelled() {
                        message(ReadError::Revoked.into())
                    } else {
                        message(ReadError::Expired.into())
                    })
                });
                if let Some(reason) = reason {
                    host.clear_document(window, reason, cx);
                }
            });
        }));
        let _installation = Some(
            cx.observe_global_in::<PdfEngine>(window, |host, window, cx| {
                host.active_document(window, cx);
            }),
        );
        let _plugin = Some(
            cx.observe_in(&self.plugin_center, window, |host, _, window, cx| {
                host.check_document_lease(window, cx);
            }),
        );
        let _visibility = cx.observe_window_visibility(window, |host, vis, _, cx| {
            if !vis.is_visible()
                && let Some(doc) = &mut host.document
            {
                for pane in &mut doc.panes {
                    pane.timer = None;
                    pane.view.pause();
                }
                cx.notify();
            }
        });
        let mut doc = Document {
            engine: Some(engine),
            lease: Some(lease),
            profile: self.document_profile(),
            owner,
            prior,
            title,
            close,
            split: cx.focus_handle(),
            screen: cx.focus_handle(),
            message: None,
            input: None,
            expires,
            panes: vec![],
            opening: None,
            _visibility,
            _guard,
            _installation,
            _plugin,
            _source_revoke: Some(source_revoke),
        };
        doc.start(Open::Authorized(source, size), window, cx);
        self.document = Some(doc);
        cx.notify();
    }

    fn check_document_lease(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let profile = self.document_profile();
        let center = self.plugin_center.read(cx);
        if self
            .document
            .as_ref()
            .is_some_and(|doc| lease_requires_revoke(doc.lease.as_ref(), profile, center))
        {
            self.revoke_document(policy::PLUGIN_REVOKED, window, cx);
        }
    }

    fn revoke_document(
        &mut self,
        reason: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tear_down_document(Some(window), Some(reason), cx);
    }

    fn active_document(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<&mut Document> {
        self.check_document_lease(window, cx);
        let profile = self.document_profile();
        let blocked = self.document.as_ref().and_then(|doc| {
            doc.engine.as_ref()?;
            doc.blocked(profile, cx)
        });
        if let Some(reason) = blocked {
            self.clear_document(window, reason, cx);
            return None;
        }
        self.document.as_mut().filter(|doc| doc.engine.is_some())
    }

    fn document_loaded(
        &mut self,
        owner: &CancelToken,
        loaded: Result<(Input, DocumentView), DocumentError>,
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
            Ok((input, view)) => {
                doc.message = None;
                doc.input = Some(input);
                let target = doc.attach(view, window, cx);
                self.document_action(&target, Action::Go(PageTarget::First), window, cx);
            }
            Err(error) => {
                let reason = if error == DocumentError::Size {
                    policy::SIZE_LIMIT
                } else {
                    message(error)
                };
                if doc.input.is_none() || invalid_authority(error) {
                    self.clear_document(window, reason, cx);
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
            doc.message = None;
            let right_focused = doc.panes.pop().is_some_and(|mut right| {
                let focused = right.has_focus(window);
                right.release_image(window);
                focused
            });
            if (right_focused || !doc.handles().iter().any(|h| h.is_focused(window)))
                && let Some(left) = doc.panes.first()
            {
                window.focus(&left.body, cx);
            }
        } else if let Some(input) = doc.input.clone() {
            doc.start(Open::Split(input), window, cx);
        }
        cx.notify();
    }

    pub(super) fn close_document(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.tear_down_document(Some(window), None, cx);
    }

    pub(super) fn release_document(&mut self, cx: &mut Context<Self>) {
        self.tear_down_document(None, None, cx);
    }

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
                self.clear_document(window, message(error), cx);
                return;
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
                pane.image = image.map(|pxs| Arc::new(RenderImage::new([image::Frame::new(pxs)])));
                pane.text = pane.view.page().and_then(|p| match &p.text {
                    PageText::Extracted(t) if !t.trim().is_empty() => Some(t.clone().into()),
                    _ => None,
                });
                pane.reconcile_focus(window, cx);
                pane.schedule(window, cx);
            }
            Err(DocumentError::Stale) => return,
            Err(error) if invalid_authority(error) => {
                self.clear_document(window, message(error), cx);
                return;
            }
            Err(error) => pane.failure = Some((page, message(error))),
        }
        cx.notify();
    }

    pub(super) fn document_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.document.is_none() {
            return;
        }
        let key = &event.keystroke;
        let mods = key.modifiers;
        if mods.control || mods.platform || mods.alt {
            return;
        }
        let name = key.key.as_str();
        if name != "escape" && self.document.as_ref().is_some_and(|d| d.engine.is_some()) {
            let _ = self.active_document(window, cx);
        }
        let Some(doc) = &mut self.document else {
            return;
        };
        let mut action = None;
        if name == "tab" {
            let handles = doc.handles();
            let n = handles.len();
            if n == 0 {
                return;
            }
            let cur = handles
                .iter()
                .position(|h| h.is_focused(window))
                .unwrap_or(n - 1);
            window.focus(handles[(cur + if mods.shift { n - 1 } else { 1 }) % n], cx);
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
                .find(|p| p.body.is_focused(window) || p.position.is_focused(window))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boundary_page_commit_rescues_disabled_button_focus_within_same_pane() {
        use {FocusFallback::*, FocusedControl::*};
        for (ctrl, page, fail, expected) in [
            (Previous, Some((1, 80)), false, Position),
            (Previous, Some((2, 80)), false, Keep),
            (Next, Some((80, 80)), false, Position),
            (Next, Some((79, 80)), false, Keep),
            (PlayOrDelay, Some((1, 1)), false, Body),
            (Retry, Some((1, 80)), false, Body),
            (Retry, Some((1, 80)), true, Keep),
        ] {
            assert_eq!(focus_after_commit(ctrl, page, fail), expected);
        }
    }

    #[test]
    fn cleared_document_without_lease_never_triggers_plugin_revoke() {
        let mut env = crate::ui::plugins::test_package::SignedScriptEnv::new();
        assert!(!lease_requires_revoke(None, None, &env.center));
        assert!(!lease_requires_revoke(None, Some((7, 9)), &env.center));
        env.center.take_runner().shutdown().unwrap();
    }
}
