//! One user action per page. The runner owns package checks, Wasm execution,
//! range budgets and result validation. GPUI owns selection and delivery.
use super::{
    Action, CHANGED, Candidates, Desktop, Picker, PluginCenter, Profile, Result,
    reading::storage::Slot,
};
use crate::ui::plugins::catalog::Lease;
use gpui::{Context, Entity, Task, Window};
use iris_base::rt::CancelToken;
use iris_plugin_host::runner::{Pending, Ready, ViewerResult};
use std::{sync::Arc, time::Instant};

const FAILED: &str = "查看器未返回可显示的内容。请核对文件格式、来源与授权，或返回原列表。";

pub(super) fn deadline(
    guard: CancelToken,
    expires: Instant,
    window: &mut Window,
    cx: &mut Context<Desktop>,
) -> Task<()> {
    let delay = cx
        .background_executor()
        .timer(expires.saturating_duration_since(Instant::now()));
    cx.spawn_in(window, async move |host, cx| {
        delay.await;
        let _ = host.update_in(cx, |host, window, cx| {
            if let Some(picker) = &mut host.viewer_picker
                && !guard.is_cancelled()
                && guard.same_token(&picker.cancel)
            {
                picker.stop(CHANGED, window, cx);
            }
        });
    })
}

pub(super) struct Active {
    center: Entity<PluginCenter>,
    lease: Lease,
    invocation: CancelToken,
    pub(super) page: Option<ViewerResult>,
}

impl Active {
    pub(super) fn current(&self, center: &PluginCenter) -> bool {
        center.inspect(|index, sessions| {
            sessions
                .iter()
                .any(|session| self.lease.matches(index, session))
        }) == Some(true)
    }
}

impl Drop for Active {
    fn drop(&mut self) {
        self.invocation.cancel();
    }
}

impl Action {
    /// Derive the target solely from the last validated response. A control
    /// cannot inject a locator or reuse one after another page was mounted.
    pub(super) fn locator(self, page: Option<&ViewerResult>) -> Result<Option<String>> {
        match (self, page) {
            (Self::Open, None) => Ok(None),
            (
                Self::PreviousPage,
                Some(ViewerResult::Display {
                    previous: Some(key),
                    ..
                }),
            )
            | (
                Self::NextPage,
                Some(ViewerResult::Display {
                    next: Some(key), ..
                }),
            ) => Ok(Some(key.clone())),
            _ => Err(CHANGED),
        }
    }
}

impl Candidates {
    pub(super) fn start(
        &self,
        center: &mut PluginCenter,
        profile: Profile,
        locator: Option<String>,
    ) -> Result<(Lease, Pending)> {
        if !self.checked || self.checking {
            return Err(CHANGED);
        }
        let offer = self
            .offers
            .get(self.row)
            .filter(|offer| offer.viewer().is_some())
            .ok_or(CHANGED)?;
        let mut reader = self.selection.reader()?;
        let cancel = reader.cancel.clone();
        let (lease, pending) = center.start_viewer(
            profile,
            offer,
            &self.selection.input,
            self.selection.extension.clone(),
            locator,
            move |offset, len| reader.read_at(offset, len),
        )?;
        if pending.cancel_token().link(&cancel).is_err() {
            center.release_activation(&lease.id);
            return Err(CHANGED);
        }
        Ok((lease, pending))
    }
}

impl Picker {
    pub(super) fn watch_input(
        &mut self,
        token: &CancelToken,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) -> Result<()> {
        // Revocation must also clear a displayed page when the runner is idle.
        let (send, receive) = async_channel::bounded(1);
        let registration = token
            .register_callback(Arc::new(move || {
                let _ = send.try_send(());
            }))
            .map_err(|_| CHANGED)?;
        let guard = self.cancel.clone();
        self.withdrawal = Some(cx.spawn_in(window, async move |host, cx| {
            let _registration = registration;
            if receive.recv().await.is_ok() {
                let _ = host.update_in(cx, |host, window, cx| {
                    if let Some(picker) = &mut host.viewer_picker
                        && !guard.is_cancelled()
                        && picker.cancel.same_token(&guard)
                    {
                        picker.stop(CHANGED, window, cx);
                    }
                });
            }
        }));
        Ok(())
    }

    pub(super) fn release_activation(&mut self, cx: &mut Context<Desktop>) {
        if let Some(active) = self.active.take() {
            active.invocation.cancel();
            active.center.update(cx, |center, cx| {
                if center.release_activation(&active.lease.id) {
                    cx.notify();
                }
            });
        }
    }

    fn submit(
        &mut self,
        action: Action,
        center: Entity<PluginCenter>,
        cx: &mut Context<Desktop>,
    ) -> Result<Pending> {
        let locator = match action {
            Action::LocatePage => Some(self.pending_locate.take().ok_or(CHANGED)?),
            Action::Open => {
                if self.active.is_some() {
                    return Err(CHANGED);
                }
                self.pending_locate.take()
            }
            _ => {
                if self.active.is_none() {
                    return Err(CHANGED);
                }
                action.locator(self.active.as_ref().and_then(|a| a.page.as_ref()))?
            }
        };
        if action == Action::LocatePage && self.active.is_none() {
            return Err(CHANGED);
        }
        self.release_activation(cx);
        self.reading.leave_page();
        let list = self.candidates.as_ref().ok_or(CHANGED)?;
        let (lease, pending) = center.update(cx, |center, cx| {
            let started = list.start(center, self.target.profile, locator);
            cx.notify();
            started
        })?;
        let invocation = pending.cancel_token();
        self.active = Some(Active {
            center,
            lease,
            invocation,
            page: None,
        });
        Ok(pending)
    }

    fn display(&mut self, ready: Ready, cx: &mut Context<Desktop>) -> Result<()> {
        let active = self.active.as_mut().ok_or(CHANGED)?;
        let list = self.candidates.as_ref().ok_or(CHANGED)?;
        let offer = list.offers.get(list.row).ok_or(CHANGED)?;
        let page = active.center.update(cx, |center, _| {
            center.finish_viewer(
                self.target.profile,
                &active.lease,
                offer,
                &list.selection.input,
                ready,
            )
        })?;
        let ViewerResult::Display {
            title,
            text,
            locator,
            ..
        } = &page
        else {
            return Err(FAILED);
        };
        if page.validate().is_err() {
            return Err(FAILED);
        }
        let (_, package, _) = list
            .current(active.center.read(cx), self.target.profile)
            .ok_or(CHANGED)?;
        self.reading.enter_page(
            *list.selection.input.identity(),
            package.sha256(),
            locator,
            title,
            text,
        );
        active.page = Some(page);
        Ok(())
    }
}

impl Desktop {
    pub(in crate::ui) fn release_viewer(&mut self, cx: &mut Context<Self>) {
        if let Some(mut picker) = self.viewer_picker.take() {
            picker.cancel.cancel();
            picker.release_activation(cx);
        }
    }

    pub(super) fn request_viewer_page(
        &mut self,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pdf_viewer = self
            .viewer_picker
            .as_ref()
            .and_then(|picker| picker.candidates.as_ref())
            .and_then(|list| list.offers.get(list.row))
            .and_then(|offer| offer.viewer())
            .is_some_and(|spec| spec.matches(None, b"%PDF-"));
        if action == Action::Open
            && !pdf_viewer
            && self.profile.as_ref().is_none_or(|c| !c.persistent())
            && let Some(mark) = self.viewer_bookmark.as_ref()
            && let Some(picker) = &mut self.viewer_picker
            && picker.pending_locate.is_none()
            && let Some(list) = picker.candidates.as_ref()
            && let Some(local) = list.selection.local()
            && let Some((_, selected, _)) =
                list.current(self.plugin_center.read(cx), picker.target.profile)
            && mark.matches_file_and_viewer(
                picker.target.profile,
                local.revision(),
                selected.sha256(),
            )
        {
            picker.pending_locate = Some(mark.locator().to_owned());
            picker.auto_restore_bookmark = true;
        }
        let Some(picker) = &mut self.viewer_picker else {
            return;
        };
        let resource_id = picker
            .candidates
            .as_ref()
            .map(|list| *list.selection.input.identity());
        let pending = match picker.submit(action, self.plugin_center.clone(), cx) {
            Ok(pending) => pending,
            Err(error) => return picker.stop(error, window, cx),
        };
        if action == Action::Open
            && let Some(active) = &picker.active
        {
            picker._deadline = deadline(picker.cancel.clone(), active.lease.expires, window, cx);
        }
        let invocation = pending.cancel_token();
        let local = picker
            .candidates
            .as_ref()
            .and_then(|list| list.selection.local());
        let lookup = if pdf_viewer {
            None
        } else {
            self.profile
                .as_ref()
                .filter(|client| client.persistent())
                .zip(local.as_ref())
                .map(|(client, local)| {
                    let profile = picker.target.profile;
                    let slot = picker
                        .candidates
                        .as_ref()
                        .and_then(|list| list.current(self.plugin_center.read(cx), profile))
                        .and_then(|(_, selected, _)| {
                            let pkg = selected.sha256();
                            let id = local.reading_id(profile.0, &pkg)?;
                            let mut slot = Slot::new(profile, id);
                            if let Some(file_id) = local.file_id(profile.0) {
                                slot = slot.with_file_meta(file_id, pkg, local.revision_digest());
                            }
                            Some(slot)
                        });
                    (client.clone(), slot, picker.cancel.clone())
                })
        };
        picker.mount(Action::Back, window, cx);
        cx.spawn_in(window, async move |host, cx| {
            let ready = pending.recv().await.map_err(|_| FAILED);
            let (ready, mut local_pdf_source) = if let Some(local) = local.filter(|_| ready.is_ok())
            {
                let verified = cx
                    .background_executor()
                    .spawn(async move {
                        local.verify()?;
                        if pdf_viewer {
                            let id = resource_id.ok_or(CHANGED)?;
                            local.open_read_source(id).map(Some)
                        } else {
                            Ok(None)
                        }
                    })
                    .await;
                match verified {
                    Ok(source) => (ready, source),
                    Err(error) => (Err(error), None),
                }
            } else {
                (ready, None)
            };
            let displayed = host.update_in(cx, |host, window, cx| {
                let Some(picker) = host.viewer_picker.as_ref().filter(|p| {
                    p.active
                        .as_ref()
                        .is_some_and(|active| active.invocation.same_token(&invocation))
                }) else {
                    if let Some(source) = local_pdf_source.take() {
                        source.revoke_all();
                    }
                    return false;
                };
                let current = host.viewer_current(picker, cx);
                let Some(picker) = &mut host.viewer_picker else {
                    if let Some(source) = local_pdf_source.take() {
                        source.revoke_all();
                    }
                    return false;
                };
                let result = if current {
                    ready.and_then(|receipt| picker.display(receipt, cx))
                } else {
                    Err(CHANGED)
                };
                match result {
                    Ok(()) if pdf_viewer => {
                        let handoff = (|| {
                            let active = picker.active.as_ref().ok_or(CHANGED)?;
                            let list = picker.candidates.as_mut().ok_or(CHANGED)?;
                            let offer = list.offers.get(list.row).ok_or(CHANGED)?;
                            if !offer
                                .viewer()
                                .is_some_and(|spec| spec.matches(None, b"%PDF-"))
                            {
                                return Err(CHANGED);
                            }
                            let lease = host.plugin_center.read(cx).take_pdf_lease(
                                picker.target.profile,
                                &active.lease,
                                offer,
                            )?;
                            let title = list.selection.title().to_owned();
                            let size = list.selection.input.size();
                            let expires = list.selection.input.expires().min(lease.expires);
                            let source = if let Some(source) = local_pdf_source.take() {
                                source
                            } else {
                                list.selection.take_authorized_source().ok_or(CHANGED)?
                            };
                            Ok((lease, title, source, size, expires))
                        })();
                        match handoff {
                            Ok((lease, title, source, size, expires)) => {
                                if let Some(mut old) = host.viewer_picker.take() {
                                    // Transfer the live PluginCenter session to Document
                                    // without releasing the activation.
                                    old.active = None;
                                    let prior =
                                        old.prior.upgrade().unwrap_or_else(|| host.focus.clone());
                                    window.focus(&prior, cx);
                                }
                                host.open_plugin_pdf(
                                    lease, title, source, size, expires, window, cx,
                                );
                            }
                            Err(error) => {
                                if let Some(source) = local_pdf_source.take() {
                                    source.revoke_all();
                                }
                                picker.stop(error, window, cx);
                            }
                        }
                        false
                    }
                    Ok(()) => {
                        if let Some(source) = local_pdf_source.take() {
                            source.revoke_all();
                        }
                        if picker.auto_restore_bookmark {
                            picker.auto_restore_bookmark = false;
                            if let Some(mark) = host.viewer_bookmark.as_ref()
                                && let Some(list) = picker.candidates.as_ref()
                                && let Some(local) = list.selection.local()
                                && let Some((_, selected, _)) =
                                    list.current(host.plugin_center.read(cx), picker.target.profile)
                                && let Some(ViewerResult::Display { text, locator, .. }) =
                                    picker.active.as_ref().and_then(|a| a.page.as_ref())
                            {
                                let chapter = super::reading::Chapter {
                                    profile: picker.target.profile,
                                    revision: local.revision(),
                                    package: selected.sha256(),
                                    locator: locator.clone(),
                                };
                                picker
                                    .reading
                                    .restore(host.appearance, mark, &chapter, text);
                            }
                        }
                        if lookup.is_some() {
                            picker.reading.checking(host.appearance);
                        }
                        picker.mount(action, window, cx);
                        true
                    }
                    Err(error) => {
                        if let Some(source) = local_pdf_source.take() {
                            source.revoke_all();
                        }
                        picker.stop(error, window, cx);
                        false
                    }
                }
            });
            if let Some(source) = local_pdf_source.take() {
                source.revoke_all();
            }
            // Finishing the guest receipt has its own deadline. A queued
            // profile read must not consume it or delay the document.
            let Some((client, slot, guard)) = lookup.filter(|_| matches!(displayed, Ok(true)))
            else {
                return;
            };
            let bookmark = match slot {
                Some(slot) => slot.read(client, guard).await,
                None => Err(iris_data::db::DbError::Invalid),
            };
            let _ = host.update_in(cx, |host, _, cx| {
                let Some(picker) = host.viewer_picker.as_ref().filter(|p| {
                    !p.reading.busy
                        && p.active
                            .as_ref()
                            .is_some_and(|active| active.invocation.same_token(&invocation))
                }) else {
                    return;
                };
                if !host.viewer_current(picker, cx) {
                    return;
                }
                if let Some(picker) = &mut host.viewer_picker
                    && let Some(ViewerResult::Display { locator, .. }) = picker
                        .active
                        .as_ref()
                        .and_then(|active| active.page.as_ref())
                {
                    picker.reading.opened(bookmark, locator, host.appearance);
                    picker.refresh_reading(cx);
                }
            });
        })
        .detach();
    }
}
