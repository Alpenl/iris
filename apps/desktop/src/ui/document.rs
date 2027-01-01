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

// Only the trusted installation service can supply this application global.
// No default installation, executable search or process startup at launch.
impl gpui::Global for PdfEngine {}

pub(super) struct Document {
    engine: Option<PdfEngine>,
    lease: PluginLease,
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
    _installation: Subscription,
    _plugin: Subscription,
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
        self._guard = None;
        self._source_revoke = None;
        self.owner.cancel();
        self.opening = None;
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
            .map(|profile| (profile.profile_id(), profile.session_id()))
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

    /// Open a PDF that has already been authorized through a verified, enabled,
    /// user-granted PDF viewer plugin whose Wasm guest validated the input.
    pub(super) fn open_plugin_pdf(
        &mut self,
        mut open: PluginPdfOpen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.document.is_some()
            || self.mode != startup::Mode::Normal
            || self.choosing
            || self.player.phase() == Phase::Closed
        {
            self.reject_plugin_pdf(&open.lease, &open.source, None, None, cx);
            return;
        }
        let profile = self.document_profile();
        if profile != Some(open.lease.profile)
            || !self
                .plugin_center
                .read(cx)
                .viewer_lease_current(&open.lease)
        {
            self.reject_plugin_pdf(
                &open.lease,
                &open.source,
                None,
                Some(policy::PLUGIN_REVOKED),
                cx,
            );
            return;
        }
        if let Some(reason) = policy::selection_error(&open.title, open.size, true) {
            self.reject_plugin_pdf(&open.lease, &open.source, None, Some(reason), cx);
            return;
        }
        // V01: Discover and verify sibling iris-pdf-worker lazily only when an
        // approved PDF viewer plugin opens a validated PDF document.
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
            .and_then(|engine| Some((engine.clone(), engine.window_token()?)))
        else {
            self.reject_plugin_pdf(
                &open.lease,
                &open.source,
                None,
                Some(policy::MISSING_ENGINE),
                cx,
            );
            return;
        };
        open.expires = open.expires.min(open.lease.expires);
        let source_token = owner.clone();
        let source_revoke =
            if Instant::now() >= open.expires || open.source.revoke_with(&owner).is_err() {
                None
            } else {
                open.source
                    .on_revoke(move || {
                        source_token.cancel();
                    })
                    .ok()
            };
        let Some(source_revoke) = source_revoke else {
            self.reject_plugin_pdf(
                &open.lease,
                &open.source,
                Some(&owner),
                Some(message(ReadError::Revoked.into())),
                cx,
            );
            return;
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
        let _guard = {
            // A removal or source revocation must retire an idle page as well as
            // an in-flight job. The callback only wakes the window.
            let token = owner.clone();
            let (wake, event) = async_channel::bounded(1);
            let registration = token.register_callback(Arc::new(move || {
                let _ = wake.try_send(());
            }));
            let timeout = cx
                .background_executor()
                .timer(expires.saturating_duration_since(Instant::now()));
            Some(cx.spawn_in(window, async move |weak, cx| {
                if let Ok(_registration) = registration {
                    let _ =
                        futures::future::select(Box::pin(timeout), Box::pin(event.recv())).await;
                }
                let _ = weak.update_in(cx, |host, window, cx| {
                    let matches = host
                        .document
                        .as_ref()
                        .is_some_and(|doc| doc.owner.same_token(&token));
                    if !matches {
                        return;
                    }
                    let plugin_valid = host.document.as_ref().is_some_and(|doc| {
                        host.plugin_center.read(cx).viewer_lease_current(&doc.lease)
                    });
                    if !plugin_valid {
                        host.revoke_document(policy::PLUGIN_REVOKED, window, cx);
                        return;
                    }
                    if let Some(doc) = &mut host.document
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
            }))
        };
        let _installation = cx.observe_global_in::<PdfEngine>(window, |host, window, cx| {
            host.active_document(window, cx);
        });
        let _plugin = cx.observe_in(&self.plugin_center, window, |host, _, window, cx| {
            host.check_document_lease(window, cx);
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
        let mut doc = Document {
            engine: Some(engine),
            lease,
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
        let valid = self.document.as_ref().is_some_and(|doc| {
            profile == Some(doc.lease.profile)
                && self.plugin_center.read(cx).viewer_lease_current(&doc.lease)
        });
        if self.document.is_some() && !valid {
            self.revoke_document(policy::PLUGIN_REVOKED, window, cx);
        }
    }

    fn revoke_document(
        &mut self,
        reason: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(mut doc) = self.document.take() {
            doc.owner.cancel();
            doc.engine = None;
            doc.opening = None;
            doc._guard = None;
            doc._source_revoke = None;
            doc.input = None;
            for mut pane in doc.panes.drain(..) {
                pane.release_image(window);
            }
            self.release_plugin_lease(&doc.lease, cx);
            let focus = doc.prior.upgrade().unwrap_or_else(|| self.focus.clone());
            window.focus(&focus, cx);
            self.message = Some(reason);
            cx.notify();
        }
    }

    fn active_document(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<&mut Document> {
        self.check_document_lease(window, cx);
        let profile = self.document_profile();
        let doc = self.document.as_mut()?;
        doc.engine.as_ref()?;
        if let Some(reason) = doc.blocked(profile, cx) {
            doc.clear(window, reason, cx);
            return None;
        }
        Some(doc)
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
            doc.owner.cancel();
            for mut pane in doc.panes.drain(..) {
                pane.release_image(window);
            }
            self.release_plugin_lease(&doc.lease, cx);
            let focus = doc.prior.upgrade().unwrap_or_else(|| self.focus.clone());
            window.focus(&focus, cx);
            cx.notify();
        }
    }

    pub(super) fn release_document(&mut self, cx: &mut Context<Self>) {
        if let Some(doc) = self.document.take() {
            doc.owner.cancel();
            self.release_plugin_lease(&doc.lease, cx);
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
