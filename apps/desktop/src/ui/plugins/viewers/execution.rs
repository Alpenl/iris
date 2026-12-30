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
            cancel.cancel();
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
                            if source.is_revoked() {
                                return Err(CHANGED);
                            }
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

#[cfg(test)]
pub(super) mod tests {
    use super::super::{
        Candidates, EMPTY, Origin, PluginCenter, Profile, check_package, presentation,
    };
    use crate::ui::{
        plugins::{Filters, catalog::Change},
        sources::{
            TestWebDavReview,
            auth_loopback::{AuthWebDavServer, ServerAuthMode},
        },
    };
    use iris_app::{
        account::{Id, Slot, VaultError},
        resources::ReadError,
    };
    use iris_base::{rt::CancelToken, text::hex_encode};
    use iris_plugin_host::{
        Capability, ProfileMode,
        catalog::{LocalApproval, LocalTrust},
        grants::Scope,
        install::{InstallStore, ReleaseVerifier},
        runner::ViewerResult,
        webdav::{Error as WebDavError, WebDavAuth},
    };
    use std::{
        collections::BTreeMap,
        fs,
        path::Path,
        sync::{Arc, Mutex},
        time::{Duration, Instant, SystemTime},
    };

    const KEY: Profile = (11, 13);

    // Disposable Ed25519-signed third-party `.cards` script viewer (`vendor.cards-deck@0.0.1`)
    // matching `.cards` OR magic prefix `CARDS1\n` (extensionless). The plugin also asserts
    // `view.url`, `view.credentials`, and `view.headers` are all `undefined` inside the sandbox.
    pub(in crate::ui::plugins::viewers) const CARDS_TEST_PUBLIC_KEY: [u8; 32] = [
        0x74, 0xc8, 0x0c, 0x6d, 0x25, 0x0e, 0xba, 0x20, 0x22, 0x7e, 0x2d, 0x00, 0x4a, 0x01, 0x15,
        0x4c, 0xe3, 0x39, 0x43, 0xbf, 0x3b, 0x6b, 0x9a, 0x7b, 0xa7, 0x28, 0x04, 0x90, 0xa6, 0xa0,
        0x26, 0x37,
    ];
    pub(in crate::ui::plugins::viewers) const CARDS_VIEWER_V1: &[u8] = &[
        0x50, 0x4b, 0x03, 0x04, 0x14, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x21, 0x00, 0xb5,
        0x8e, 0xfb, 0x8c, 0xfe, 0x00, 0x00, 0x00, 0xfe, 0x00, 0x00, 0x00, 0x0b, 0x00, 0x00, 0x00,
        0x70, 0x6c, 0x75, 0x67, 0x69, 0x6e, 0x2e, 0x6a, 0x73, 0x6f, 0x6e, 0x7b, 0x22, 0x69, 0x64,
        0x22, 0x3a, 0x22, 0x76, 0x65, 0x6e, 0x64, 0x6f, 0x72, 0x2e, 0x63, 0x61, 0x72, 0x64, 0x73,
        0x2d, 0x64, 0x65, 0x63, 0x6b, 0x22, 0x2c, 0x22, 0x6e, 0x61, 0x6d, 0x65, 0x22, 0x3a, 0x22,
        0x43, 0x61, 0x72, 0x64, 0x73, 0x20, 0x44, 0x65, 0x63, 0x6b, 0x20, 0x56, 0x69, 0x65, 0x77,
        0x65, 0x72, 0x22, 0x2c, 0x22, 0x76, 0x65, 0x72, 0x73, 0x69, 0x6f, 0x6e, 0x22, 0x3a, 0x22,
        0x30, 0x2e, 0x30, 0x2e, 0x31, 0x22, 0x2c, 0x22, 0x61, 0x70, 0x69, 0x5f, 0x76, 0x65, 0x72,
        0x73, 0x69, 0x6f, 0x6e, 0x22, 0x3a, 0x22, 0x30, 0x2e, 0x30, 0x2e, 0x31, 0x30, 0x22, 0x2c,
        0x22, 0x70, 0x72, 0x6f, 0x74, 0x6f, 0x63, 0x6f, 0x6c, 0x22, 0x3a, 0x32, 0x2c, 0x22, 0x61,
        0x62, 0x69, 0x22, 0x3a, 0x32, 0x2c, 0x22, 0x65, 0x6e, 0x74, 0x72, 0x79, 0x22, 0x3a, 0x22,
        0x70, 0x6c, 0x75, 0x67, 0x69, 0x6e, 0x2e, 0x6a, 0x73, 0x22, 0x2c, 0x22, 0x70, 0x65, 0x72,
        0x6d, 0x69, 0x73, 0x73, 0x69, 0x6f, 0x6e, 0x73, 0x22, 0x3a, 0x5b, 0x22, 0x72, 0x65, 0x61,
        0x64, 0x5f, 0x73, 0x65, 0x6c, 0x65, 0x63, 0x74, 0x65, 0x64, 0x5f, 0x72, 0x65, 0x73, 0x6f,
        0x75, 0x72, 0x63, 0x65, 0x22, 0x5d, 0x2c, 0x22, 0x76, 0x69, 0x65, 0x77, 0x65, 0x72, 0x22,
        0x3a, 0x7b, 0x22, 0x65, 0x78, 0x70, 0x65, 0x72, 0x69, 0x6d, 0x65, 0x6e, 0x74, 0x22, 0x3a,
        0x31, 0x2c, 0x22, 0x65, 0x78, 0x74, 0x65, 0x6e, 0x73, 0x69, 0x6f, 0x6e, 0x73, 0x22, 0x3a,
        0x5b, 0x22, 0x63, 0x61, 0x72, 0x64, 0x73, 0x22, 0x5d, 0x2c, 0x22, 0x6d, 0x61, 0x67, 0x69,
        0x63, 0x5f, 0x68, 0x65, 0x78, 0x22, 0x3a, 0x22, 0x34, 0x33, 0x34, 0x31, 0x35, 0x32, 0x34,
        0x34, 0x35, 0x33, 0x33, 0x31, 0x30, 0x61, 0x22, 0x7d, 0x7d, 0x50, 0x4b, 0x03, 0x04, 0x14,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x21, 0x00, 0xcc, 0x86, 0xae, 0x6f, 0x16, 0x02,
        0x00, 0x00, 0x16, 0x02, 0x00, 0x00, 0x09, 0x00, 0x00, 0x00, 0x70, 0x6c, 0x75, 0x67, 0x69,
        0x6e, 0x2e, 0x6a, 0x73, 0x65, 0x78, 0x70, 0x6f, 0x72, 0x74, 0x20, 0x61, 0x73, 0x79, 0x6e,
        0x63, 0x20, 0x66, 0x75, 0x6e, 0x63, 0x74, 0x69, 0x6f, 0x6e, 0x20, 0x6f, 0x70, 0x65, 0x6e,
        0x28, 0x76, 0x69, 0x65, 0x77, 0x29, 0x20, 0x7b, 0x0a, 0x20, 0x20, 0x69, 0x66, 0x20, 0x28,
        0x74, 0x79, 0x70, 0x65, 0x6f, 0x66, 0x20, 0x76, 0x69, 0x65, 0x77, 0x2e, 0x75, 0x72, 0x6c,
        0x20, 0x21, 0x3d, 0x3d, 0x20, 0x22, 0x75, 0x6e, 0x64, 0x65, 0x66, 0x69, 0x6e, 0x65, 0x64,
        0x22, 0x20, 0x7c, 0x7c, 0x20, 0x74, 0x79, 0x70, 0x65, 0x6f, 0x66, 0x20, 0x76, 0x69, 0x65,
        0x77, 0x2e, 0x63, 0x72, 0x65, 0x64, 0x65, 0x6e, 0x74, 0x69, 0x61, 0x6c, 0x73, 0x20, 0x21,
        0x3d, 0x3d, 0x20, 0x22, 0x75, 0x6e, 0x64, 0x65, 0x66, 0x69, 0x6e, 0x65, 0x64, 0x22, 0x20,
        0x7c, 0x7c, 0x20, 0x74, 0x79, 0x70, 0x65, 0x6f, 0x66, 0x20, 0x76, 0x69, 0x65, 0x77, 0x2e,
        0x68, 0x65, 0x61, 0x64, 0x65, 0x72, 0x73, 0x20, 0x21, 0x3d, 0x3d, 0x20, 0x22, 0x75, 0x6e,
        0x64, 0x65, 0x66, 0x69, 0x6e, 0x65, 0x64, 0x22, 0x29, 0x20, 0x7b, 0x0a, 0x20, 0x20, 0x20,
        0x20, 0x74, 0x68, 0x72, 0x6f, 0x77, 0x20, 0x6e, 0x65, 0x77, 0x20, 0x45, 0x72, 0x72, 0x6f,
        0x72, 0x28, 0x22, 0x75, 0x6e, 0x65, 0x78, 0x70, 0x65, 0x63, 0x74, 0x65, 0x64, 0x20, 0x68,
        0x6f, 0x73, 0x74, 0x20, 0x74, 0x72, 0x61, 0x6e, 0x73, 0x70, 0x6f, 0x72, 0x74, 0x20, 0x6c,
        0x65, 0x61, 0x6b, 0x22, 0x29, 0x3b, 0x0a, 0x20, 0x20, 0x7d, 0x0a, 0x20, 0x20, 0x63, 0x6f,
        0x6e, 0x73, 0x74, 0x20, 0x72, 0x61, 0x77, 0x20, 0x3d, 0x20, 0x61, 0x77, 0x61, 0x69, 0x74,
        0x20, 0x76, 0x69, 0x65, 0x77, 0x2e, 0x72, 0x65, 0x73, 0x6f, 0x75, 0x72, 0x63, 0x65, 0x2e,
        0x72, 0x65, 0x61, 0x64, 0x54, 0x65, 0x78, 0x74, 0x28, 0x7b, 0x20, 0x6d, 0x61, 0x78, 0x42,
        0x79, 0x74, 0x65, 0x73, 0x3a, 0x20, 0x34, 0x30, 0x39, 0x36, 0x20, 0x7d, 0x29, 0x3b, 0x0a,
        0x20, 0x20, 0x63, 0x6f, 0x6e, 0x73, 0x74, 0x20, 0x6c, 0x69, 0x6e, 0x65, 0x73, 0x20, 0x3d,
        0x20, 0x72, 0x61, 0x77, 0x2e, 0x74, 0x72, 0x69, 0x6d, 0x28, 0x29, 0x2e, 0x73, 0x70, 0x6c,
        0x69, 0x74, 0x28, 0x2f, 0x5c, 0x72, 0x3f, 0x5c, 0x6e, 0x2f, 0x29, 0x2e, 0x66, 0x69, 0x6c,
        0x74, 0x65, 0x72, 0x28, 0x42, 0x6f, 0x6f, 0x6c, 0x65, 0x61, 0x6e, 0x29, 0x3b, 0x0a, 0x20,
        0x20, 0x69, 0x66, 0x20, 0x28, 0x6c, 0x69, 0x6e, 0x65, 0x73, 0x2e, 0x6c, 0x65, 0x6e, 0x67,
        0x74, 0x68, 0x20, 0x3c, 0x20, 0x32, 0x20, 0x7c, 0x7c, 0x20, 0x6c, 0x69, 0x6e, 0x65, 0x73,
        0x5b, 0x30, 0x5d, 0x20, 0x21, 0x3d, 0x3d, 0x20, 0x22, 0x43, 0x41, 0x52, 0x44, 0x53, 0x31,
        0x22, 0x29, 0x20, 0x7b, 0x0a, 0x20, 0x20, 0x20, 0x20, 0x74, 0x68, 0x72, 0x6f, 0x77, 0x20,
        0x6e, 0x65, 0x77, 0x20, 0x45, 0x72, 0x72, 0x6f, 0x72, 0x28, 0x22, 0x69, 0x6e, 0x76, 0x61,
        0x6c, 0x69, 0x64, 0x20, 0x63, 0x61, 0x72, 0x64, 0x73, 0x20, 0x68, 0x65, 0x61, 0x64, 0x65,
        0x72, 0x22, 0x29, 0x3b, 0x0a, 0x20, 0x20, 0x7d, 0x0a, 0x20, 0x20, 0x63, 0x6f, 0x6e, 0x73,
        0x74, 0x20, 0x63, 0x61, 0x72, 0x64, 0x73, 0x20, 0x3d, 0x20, 0x6c, 0x69, 0x6e, 0x65, 0x73,
        0x2e, 0x73, 0x6c, 0x69, 0x63, 0x65, 0x28, 0x31, 0x29, 0x3b, 0x0a, 0x20, 0x20, 0x72, 0x65,
        0x74, 0x75, 0x72, 0x6e, 0x20, 0x76, 0x69, 0x65, 0x77, 0x2e, 0x75, 0x69, 0x2e, 0x6c, 0x69,
        0x73, 0x74, 0x28, 0x63, 0x61, 0x72, 0x64, 0x73, 0x2c, 0x20, 0x28, 0x63, 0x61, 0x72, 0x64,
        0x29, 0x20, 0x3d, 0x3e, 0x20, 0x76, 0x69, 0x65, 0x77, 0x2e, 0x75, 0x69, 0x2e, 0x74, 0x65,
        0x78, 0x74, 0x28, 0x63, 0x61, 0x72, 0x64, 0x29, 0x29, 0x3b, 0x0a, 0x7d, 0x0a, 0x50, 0x4b,
        0x01, 0x02, 0x14, 0x03, 0x14, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x21, 0x00, 0xb5,
        0x8e, 0xfb, 0x8c, 0xfe, 0x00, 0x00, 0x00, 0xfe, 0x00, 0x00, 0x00, 0x0b, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xa4, 0x81, 0x00, 0x00, 0x00, 0x00, 0x70,
        0x6c, 0x75, 0x67, 0x69, 0x6e, 0x2e, 0x6a, 0x73, 0x6f, 0x6e, 0x50, 0x4b, 0x01, 0x02, 0x14,
        0x03, 0x14, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x21, 0x00, 0xcc, 0x86, 0xae, 0x6f,
        0x16, 0x02, 0x00, 0x00, 0x16, 0x02, 0x00, 0x00, 0x09, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0xa4, 0x81, 0x27, 0x01, 0x00, 0x00, 0x70, 0x6c, 0x75, 0x67,
        0x69, 0x6e, 0x2e, 0x6a, 0x73, 0x50, 0x4b, 0x05, 0x06, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00,
        0x02, 0x00, 0x70, 0x00, 0x00, 0x00, 0x64, 0x03, 0x00, 0x00, 0x00, 0x00,
    ];
    pub(in crate::ui::plugins::viewers) const CARDS_VIEWER_V1_SHA: [u8; 32] = [
        0x08, 0x63, 0xce, 0xda, 0x10, 0x24, 0x9d, 0xae, 0x10, 0x2c, 0x15, 0xb9, 0x57, 0x4d, 0x7f,
        0x66, 0x1b, 0xa5, 0x8b, 0xbe, 0xbc, 0x7c, 0xf4, 0xc9, 0xdc, 0xb6, 0xcc, 0xa4, 0xd5, 0x45,
        0xba, 0x7a,
    ];
    pub(in crate::ui::plugins::viewers) const CARDS_VIEWER_V1_SIG: [u8; 64] = [
        0x6d, 0x16, 0x03, 0x2d, 0x44, 0x81, 0xde, 0x4f, 0x5c, 0x5c, 0xca, 0xb2, 0x8b, 0xa7, 0x3c,
        0x95, 0x5e, 0x65, 0x0b, 0xfa, 0x7d, 0x2d, 0x4a, 0x9a, 0xdc, 0x3b, 0x96, 0x3d, 0x78, 0x66,
        0x89, 0x56, 0x4e, 0x3d, 0xfc, 0x1f, 0x19, 0xb8, 0x57, 0xc5, 0x57, 0xaf, 0x55, 0xa6, 0xfa,
        0x86, 0xf4, 0xd0, 0x24, 0x01, 0x9d, 0xa4, 0x74, 0x07, 0x69, 0xc4, 0xfd, 0xb3, 0xe1, 0x72,
        0x8f, 0xdf, 0x45, 0x0e,
    ];

    #[derive(Default)]
    pub(in crate::ui::plugins::viewers) struct EphemeralVault(Mutex<BTreeMap<String, Vec<u8>>>);

    impl crate::platform::credentials::CredentialVault for EphemeralVault {
        fn store(&self, slot: Slot, secret: &[u8]) -> std::result::Result<(), VaultError> {
            let encoded = crate::platform::credentials::encode_envelope(slot.credential, secret)?;
            self.0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(crate::platform::credentials::slot_key(slot), encoded);
            Ok(())
        }

        fn load(&self, slot: Slot) -> std::result::Result<Option<(Id, Vec<u8>)>, VaultError> {
            self.0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&crate::platform::credentials::slot_key(slot))
                .map(|b| crate::platform::credentials::decode_envelope(b))
                .transpose()
        }

        fn remove_if_matches(&self, slot: Slot) -> std::result::Result<bool, VaultError> {
            let mut guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
            let key = crate::platform::credentials::slot_key(slot);
            let Some(raw) = guard.get(&key) else {
                return Ok(false);
            };
            let (stored, _) = crate::platform::credentials::decode_envelope(raw)?;
            if stored != slot.credential {
                return Err(VaultError::ChangedOrUnreadable);
            }
            Ok(guard.remove(&key).is_some())
        }
    }

    pub(in crate::ui::plugins::viewers) fn install_cards_viewer(
        root: &Path,
        trust: &LocalTrust,
    ) -> InstallStore {
        if trust.verify("vendor.cards-deck", "0.0.1").is_err() {
            let now = SystemTime::now();
            let approval = LocalApproval {
                public_key: CARDS_TEST_PUBLIC_KEY,
                repository: "vendor/cards-deck".into(),
                plugin_id: "vendor.cards-deck".into(),
                version: "0.0.1".into(),
                sha256: CARDS_VIEWER_V1_SHA,
                host_version: env!("CARGO_PKG_VERSION").into(),
                approved_at: now - Duration::from_secs(30),
                valid_until: now + Duration::from_secs(600),
                allow_rollback: false,
            };
            let sums = format!(
                "{}  vendor.cards-deck-v0.0.1.irisplugin\n",
                hex_encode(&CARDS_VIEWER_V1_SHA)
            );
            trust
                .approve(approval, sums.as_bytes(), &CARDS_VIEWER_V1_SIG)
                .unwrap();
        }
        let dir = root.join("plugins");
        if !dir.exists() {
            fs::create_dir(&dir).unwrap();
        }
        let path = root.join("vendor.cards-deck-v0.0.1.irisplugin");
        fs::write(&path, CARDS_VIEWER_V1).unwrap();
        let store = InstallStore::open(&dir, ProfileMode::Normal).unwrap();
        let review = store.review(&path, trust).unwrap();
        store.install(review, trust).unwrap();
        store
    }

    fn scan(center: &mut PluginCenter, root: &Path) {
        let scan = center
            .scan_request(KEY)
            .unwrap()
            .open(root)
            .unwrap()
            .read(&CancelToken::new())
            .unwrap();
        center.reconcile(scan);
    }

    fn wait_for(duration: Duration) {
        let deadline = Instant::now() + duration;
        while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
            std::thread::park_timeout(remaining);
        }
    }

    #[test]
    fn authenticated_webdav_cards_viewer_reads_via_renewing_reader_with_zero_leak_and_full_revocation()
     {
        let cards_payload = b"CARDS1\nSolar System\nEuropa Ocean\nTitan Haze\n";
        let extless_payload = b"CARDS1\nNo Extension Card\n";
        let secret_user = "dav-cards-user";
        let secret_pass = "VerySecret!CardsPass42";

        for (server_mode, auth) in [
            (
                ServerAuthMode::Basic,
                WebDavAuth::basic(secret_user, secret_pass).unwrap(),
            ),
            (
                ServerAuthMode::DigestSha256,
                WebDavAuth::digest(secret_user, secret_pass).unwrap(),
            ),
        ] {
            let server = AuthWebDavServer::start(
                server_mode,
                &[(secret_user, secret_pass)],
                &[
                    ("study.cards", cards_payload, "\"c1\""),
                    ("opaque-cards", extless_payload, "\"c2\""),
                ],
            );

            // Anonymous access rejected with 401 -> AuthRequired.
            let anon = TestWebDavReview::new(&server.dav_url())
                .unwrap()
                .approve_with_vault(KEY.0, Arc::new(EphemeralVault::default()))
                .unwrap();
            assert_eq!(
                anon.request(anon.folder().clone()).unwrap().run().err(),
                Some(WebDavError::AuthRequired)
            );
            drop(anon);

            // Authenticated session lists unknown `.cards` and extensionless files with zero suffix filtering.
            let vault = Arc::new(EphemeralVault::default());
            let mut session = TestWebDavReview::with_auth(&server.dav_url(), auth)
                .unwrap()
                .approve_with_vault(KEY.0, vault.clone())
                .unwrap();
            assert!(session.is_authenticated());
            assert_ne!(session.account(), 0);
            let listing = session
                .request(session.folder().clone())
                .unwrap()
                .run()
                .unwrap();
            session.receive(listing).unwrap();
            assert_eq!(session.rows().len(), 2);

            // Install verified third-party `.cards` script viewer.
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            let trust = LocalTrust::default();
            let store = install_cards_viewer(&root, &trust);
            let mut center = PluginCenter::with_trust(ProfileMode::Normal, trust.clone());
            scan(&mut center, &root);

            // 1. Open both `study.cards` and extensionless `opaque-cards` through the viewer plugin.
            for (row, expected_text) in [(0usize, "Solar System"), (1usize, "No Extension Card")] {
                let file = session.open(row).unwrap();
                assert_eq!(file.source.identity().account, session.account());
                let view = center.reserve_viewer(KEY).unwrap();
                let selection = Origin::Authorized(file.source, file.title)
                    .prepare(KEY.0, view)
                    .unwrap()
                    .bind(
                        Scope::normal(KEY.0, 100 + row as u64, view, 0),
                        file.expires,
                        &CancelToken::new(),
                    )
                    .unwrap();
                let mut list = Candidates::collect(&center, KEY, selection).unwrap();
                assert_eq!(list.offers.len(), 1);
                check_package(
                    list.current(&center, KEY).unwrap(),
                    None,
                    list.selection.input.token(),
                )
                .unwrap();
                list.checked = true;
                let (lease, pending) = list.start(&mut center, KEY, None).unwrap();
                let ready = futures::executor::block_on(pending.recv()).unwrap();
                let page = center
                    .finish_viewer(KEY, &lease, &list.offers[0], &list.selection.input, ready)
                    .unwrap();
                let text = presentation::page_text("vendor.cards-deck", "0.0.1", &page).unwrap();
                assert!(text.contains(expected_text), "got: {text}");
                // Zero credentials or URL ever leaked into viewer output.
                assert!(!text.contains(secret_user));
                assert!(!text.contains(secret_pass));
                assert!(!text.contains("http://"));
                assert!(!text.contains("Authorization"));
                assert!(matches!(page, ViewerResult::Display { .. }));
                assert!(center.release_activation(&lease.id));
            }

            // 2. Bounded RenewingReader lease renewal across reads over real authenticated WebDAV,
            //    followed by immediate termination on disconnect/revoke (zero extra HTTP requests).
            let file = session.open(0).unwrap();
            let view = center.reserve_viewer(KEY).unwrap();
            let selection = Origin::Authorized(file.source, file.title)
                .prepare(KEY.0, view)
                .unwrap()
                .bind(
                    Scope::normal(KEY.0, 110, view, 0),
                    Instant::now() + Duration::from_secs(30),
                    &CancelToken::new(),
                )
                .unwrap();
            let mut reader = selection
                .reader_with_renewal(Duration::from_millis(25), Duration::from_millis(50), 2)
                .unwrap();
            assert_eq!(reader.read_at(0, 6).unwrap(), b"CARDS1");
            assert_eq!(reader.renewals(), 0);
            wait_for(Duration::from_millis(35));
            assert_eq!(reader.read_at(7, 5).unwrap(), b"Solar");
            assert_eq!(reader.renewals(), 1);
            wait_for(Duration::from_millis(35));
            assert_eq!(reader.read_at(13, 6).unwrap(), b"System");
            assert_eq!(reader.renewals(), 2);
            // Exceeding max_renewals fails closed with Expired (zero retry loop).
            wait_for(Duration::from_millis(35));
            assert_eq!(reader.read_at(0, 6), Err(ReadError::Expired));
            assert!(!reader.is_active());

            // 3. Expiry immediately stops reader without further network requests.
            let exp_file = session.open(0).unwrap();
            let exp_view = center.reserve_viewer(KEY).unwrap();
            let exp_sel = Origin::Authorized(exp_file.source, exp_file.title)
                .prepare(KEY.0, exp_view)
                .unwrap()
                .bind(
                    Scope::normal(KEY.0, 111, exp_view, 0),
                    Instant::now() + Duration::from_millis(25),
                    &CancelToken::new(),
                )
                .unwrap();
            let mut exp_reader = exp_sel.reader().unwrap();
            wait_for(Duration::from_millis(40));
            let count_before_expired = server.request_count();
            assert_eq!(exp_reader.read_at(0, 6), Err(ReadError::Expired));
            assert_eq!(server.request_count(), count_before_expired);

            // 4. Plugin lifecycle: Disable, Permission Revoke, Uninstall, Trust Revoke all
            //    immediately block active authenticated WebDAV viewer invocations.
            let live_file = session.open(0).unwrap();
            let live_view = center.reserve_viewer(KEY).unwrap();
            let live_sel = Origin::Authorized(live_file.source, live_file.title)
                .prepare(KEY.0, live_view)
                .unwrap()
                .bind(
                    Scope::normal(KEY.0, 112, live_view, 0),
                    live_file.expires,
                    &CancelToken::new(),
                )
                .unwrap();
            let mut list = Candidates::collect(&center, KEY, live_sel).unwrap();
            check_package(
                list.current(&center, KEY).unwrap(),
                None,
                list.selection.input.token(),
            )
            .unwrap();
            list.checked = true;
            let (lease, pending) = list.start(&mut center, KEY, None).unwrap();
            let ready = futures::executor::block_on(pending.recv()).unwrap();
            let snap = center.snapshot(ProfileMode::Normal, Filters::default(), None);
            assert!(center.apply(ProfileMode::Normal, &snap, Change::Disable));
            assert!(
                center
                    .finish_viewer(KEY, &lease, &list.offers[0], &list.selection.input, ready)
                    .is_err()
            );
            center.release_activation(&lease.id);

            // Re-run and revoke ReadSelectedResource permission.
            let (lease2, pending2) = list.start(&mut center, KEY, None).unwrap();
            let ready2 = futures::executor::block_on(pending2.recv()).unwrap();
            let snap2 = center.snapshot(ProfileMode::Normal, Filters::default(), None);
            assert!(center.apply(
                ProfileMode::Normal,
                &snap2,
                Change::Revoke(Capability::ReadSelectedResource)
            ));
            assert!(
                center
                    .finish_viewer(KEY, &lease2, &list.offers[0], &list.selection.input, ready2)
                    .is_err()
            );
            center.release_activation(&lease2.id);

            // Disconnect WebDAV session -> reader & selection terminate immediately with zero extra GETs.
            let mut active_reader = list.selection.reader().unwrap();
            assert_eq!(active_reader.read_at(0, 6).unwrap(), b"CARDS1");
            session.revoke();
            let reqs_at_disconnect = server.request_count();
            assert_eq!(active_reader.read_at(0, 6), Err(ReadError::Revoked));
            assert!(!list.selection.input.current());
            assert!(list.start(&mut center, KEY, None).is_err());
            assert_eq!(server.request_count(), reqs_at_disconnect);

            // Uninstall + trust revoke blocks future opens even for a fresh session.
            let snap3 = center.snapshot(ProfileMode::Normal, Filters::default(), None);
            let selected = center.selected_release(KEY, &snap3).unwrap();
            let (center_store, _) = center.installer(KEY, &snap3).unwrap();
            assert!(center.retire_selection(KEY, &snap3, &selected, false));
            center_store.unwrap().uninstall(&selected).unwrap();
            trust.revoke_version("vendor.cards-deck", "0.0.1");
            trust.persist_revocations(&store).unwrap();
            scan(&mut center, &root);

            let fresh_auth = match server_mode {
                ServerAuthMode::Basic => WebDavAuth::basic(secret_user, secret_pass).unwrap(),
                _ => WebDavAuth::digest(secret_user, secret_pass).unwrap(),
            };
            let mut fresh = TestWebDavReview::with_auth(&server.dav_url(), fresh_auth)
                .unwrap()
                .approve_with_vault(KEY.0, vault)
                .unwrap();
            let fresh_listing = fresh
                .request(fresh.folder().clone())
                .unwrap()
                .run()
                .unwrap();
            fresh.receive(fresh_listing).unwrap();
            let fresh_file = fresh.open(0).unwrap();
            let fresh_view = center.reserve_viewer(KEY).unwrap();
            let fresh_sel = Origin::Authorized(fresh_file.source, fresh_file.title)
                .prepare(KEY.0, fresh_view)
                .unwrap()
                .bind(
                    Scope::normal(KEY.0, 113, fresh_view, 0),
                    fresh_file.expires,
                    &CancelToken::new(),
                )
                .unwrap();
            assert_eq!(
                Candidates::collect(&center, KEY, fresh_sel).err(),
                Some(EMPTY)
            );
            center.take_runner().shutdown().unwrap();
        }
    }

    #[test]
    fn authenticated_webdav_server_credential_revocation_stops_reader_immediately() {
        let server = AuthWebDavServer::start(
            ServerAuthMode::DigestSha256,
            &[("alice", "pw-1")],
            &[("study.cards", b"CARDS1\nLineA\nLineB\n", "\"e1\"")],
        );
        let mut session = TestWebDavReview::with_auth(
            &server.dav_url(),
            WebDavAuth::digest("alice", "pw-1").unwrap(),
        )
        .unwrap()
        .approve_with_vault(KEY.0, Arc::new(EphemeralVault::default()))
        .unwrap();
        let listing = session
            .request(session.folder().clone())
            .unwrap()
            .run()
            .unwrap();
        session.receive(listing).unwrap();
        let file = session.open(0).unwrap();
        let selection = Origin::Authorized(file.source, file.title)
            .prepare(KEY.0, 1)
            .unwrap()
            .bind(
                Scope::normal(KEY.0, 200, 1, 0),
                file.expires,
                &CancelToken::new(),
            )
            .unwrap();
        let mut reader = selection.reader().unwrap();
        assert_eq!(reader.read_at(0, 6).unwrap(), b"CARDS1");

        // Server revokes user credentials; next authenticated GET gets 401 -> Denied -> cancels source.
        server.revoke_user("alice");
        assert_eq!(reader.read_at(7, 5), Err(ReadError::Denied));
        assert!(!selection.input.current());
        let after_denied = server.request_count();
        assert_eq!(reader.read_at(0, 6), Err(ReadError::Revoked));
        assert_eq!(server.request_count(), after_denied);
    }

    #[derive(serde::Deserialize)]
    struct ProbePackageSpec {
        plugin_id: String,
        version: String,
        repository: String,
        archive: String,
        sha256_hex: String,
        public_key_hex: String,
        release_dir: String,
    }

    #[derive(serde::Deserialize)]
    struct ProbeExternalSpec {
        spec: ProbePackageSpec,
        local_file: String,
        remote_filename: String,
        expect_substr: String,
    }

    #[derive(serde::Deserialize)]
    struct ProbeWebDavSpec {
        basic_url: String,
        digest_url: String,
        username: String,
        password: String,
        wrong_password: String,
        pdf_filename: String,
        extensionless_pdf_filename: String,
        unknown_filename: String,
        packages_dir: String,
        pdf_viewer: ProbePackageSpec,
        external: Option<ProbeExternalSpec>,
    }

    fn decode_hex_fixed<const N: usize>(hex: &str) -> [u8; N] {
        assert_eq!(hex.len(), N * 2, "invalid hex length");
        let mut out = [0u8; N];
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap();
        }
        out
    }

    fn resolve_release_dir(packages_dir: &Path, release_dir: &str) -> std::path::PathBuf {
        let p = Path::new(release_dir);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            packages_dir.join(p)
        }
    }

    fn approve_and_install_probe_pkg(
        root: &Path,
        packages_dir: &Path,
        trust: &LocalTrust,
        spec: &ProbePackageSpec,
    ) -> InstallStore {
        let release_dir = resolve_release_dir(packages_dir, &spec.release_dir);
        let archive_path = release_dir.join(&spec.archive);
        let dir = root.join("plugins");
        if !dir.exists() {
            fs::create_dir(&dir).unwrap();
        }
        let store = InstallStore::open(&dir, ProfileMode::Normal).unwrap();
        // Verify unsigned/untrusted package is rejected first.
        let empty_trust = LocalTrust::default();
        assert!(matches!(
            store.review(&archive_path, &empty_trust),
            Err(iris_plugin_host::install::InstallError::Untrusted)
        ));
        if trust.verify(&spec.plugin_id, &spec.version).is_err() {
            let now = SystemTime::now();
            trust
                .approve_local(
                    LocalApproval {
                        public_key: decode_hex_fixed::<32>(&spec.public_key_hex),
                        repository: spec.repository.clone(),
                        plugin_id: spec.plugin_id.clone(),
                        version: spec.version.clone(),
                        sha256: decode_hex_fixed::<32>(&spec.sha256_hex),
                        host_version: env!("CARGO_PKG_VERSION").into(),
                        approved_at: now - Duration::from_secs(60),
                        valid_until: now + Duration::from_secs(3600),
                        allow_rollback: false,
                    },
                    &release_dir,
                )
                .unwrap();
        }
        let review = store.review(&archive_path, trust).unwrap();
        store.install(review, trust).unwrap();
        store
    }

    fn run_viewer_display(
        center: &mut PluginCenter,
        origin: Origin,
        window: u64,
        plugin_id: &str,
    ) -> std::result::Result<
        (Candidates, crate::ui::plugins::catalog::Lease, ViewerResult),
        &'static str,
    > {
        let view = center.reserve_viewer(KEY).ok_or(super::super::CHANGED)?;
        let expires = Instant::now() + Duration::from_secs(120);
        let selection = origin.prepare(KEY.0, view)?.bind(
            Scope::normal(KEY.0, window, view, 0),
            expires,
            &CancelToken::new(),
        )?;
        let mut list = Candidates::collect(center, KEY, selection)?;
        let idx = list
            .offers
            .iter()
            .position(|offer| offer.owner().id() == plugin_id)
            .ok_or(EMPTY)?;
        list.row = idx;
        check_package(
            list.current(center, KEY).ok_or(super::super::CHANGED)?,
            list.selection.local(),
            list.selection.input.token(),
        )?;
        list.checked = true;
        let (lease, pending) = list.start(center, KEY, None)?;
        let ready =
            futures::executor::block_on(pending.recv()).map_err(|_| super::super::CHANGED)?;
        let page = match center.finish_viewer(
            KEY,
            &lease,
            &list.offers[list.row],
            &list.selection.input,
            ready,
        ) {
            Ok(page) => page,
            Err(err) => {
                center.release_activation(&lease.id);
                return Err(err);
            }
        };
        Ok((list, lease, page))
    }

    /// Ordinary-build (zero-devtools) external probe hook for Batch 4 V02 & M3-2j/V04.
    /// Consumes `IRIS_BATCH4_WEBDAV_SPEC` JSON pointing at live loopback Basic & Digest
    /// WebDAV servers and externally signed `.irisplugin` packages.
    #[test]
    #[ignore = "invoked by scripts/probe_batch4_webdav_v02.py with live loopback WebDAV servers and signed .irisplugin packages"]
    fn probe_batch4_external_webdav_v02() {
        use crate::platform::pdf::{ApprovedPdfHost, PdfEngine, host};
        use iris_app::{
            document::{DocumentError, DocumentView, PageTarget, PageText},
            resources::ReadPurpose,
        };
        use iris_base::fs_util::new_file::content_sha256;

        let spec_path = std::env::var_os("IRIS_BATCH4_WEBDAV_SPEC")
            .expect("IRIS_BATCH4_WEBDAV_SPEC must be set");
        let spec: ProbeWebDavSpec =
            serde_json::from_slice(&fs::read(&spec_path).expect("read spec JSON"))
                .expect("parse IRIS_BATCH4_WEBDAV_SPEC JSON");
        let packages_dir = std::path::PathBuf::from(&spec.packages_dir);
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();

        // 1. Anonymous 401 (Error::AuthRequired) & wrong password rejected on Basic and Digest.
        for url in [&spec.basic_url, &spec.digest_url] {
            let anon = TestWebDavReview::new(url)
                .unwrap()
                .approve_with_vault(KEY.0, Arc::new(EphemeralVault::default()))
                .unwrap();
            assert_eq!(
                anon.request(anon.folder().clone()).unwrap().run().err(),
                Some(WebDavError::AuthRequired)
            );
            drop(anon);
        }
        let bad_basic = TestWebDavReview::with_auth(
            &spec.basic_url,
            WebDavAuth::basic(&spec.username, &spec.wrong_password).unwrap(),
        )
        .unwrap()
        .approve_with_vault(KEY.0, Arc::new(EphemeralVault::default()))
        .unwrap();
        assert_eq!(
            bad_basic
                .request(bad_basic.folder().clone())
                .unwrap()
                .run()
                .err(),
            Some(WebDavError::AuthRequired)
        );
        drop(bad_basic);

        let bad_digest = TestWebDavReview::with_auth(
            &spec.digest_url,
            WebDavAuth::digest(&spec.username, &spec.wrong_password).unwrap(),
        )
        .unwrap()
        .approve_with_vault(KEY.0, Arc::new(EphemeralVault::default()))
        .unwrap();
        assert_eq!(
            bad_digest
                .request(bad_digest.folder().clone())
                .unwrap()
                .run()
                .err(),
            Some(WebDavError::AuthRequired)
        );
        drop(bad_digest);

        // 2. Authenticated Basic, Digest, and Auto PROPFIND enumerate pdf, extensionless pdf,
        //    and unknown format with zero suffix filtering and nonzero account().
        let vault = Arc::new(EphemeralVault::default());
        let check_listing = |url: &str, auth: WebDavAuth| {
            let mut session = TestWebDavReview::with_auth(url, auth)
                .unwrap()
                .approve_with_vault(KEY.0, vault.clone())
                .unwrap();
            assert!(session.is_authenticated());
            assert_ne!(session.account(), 0);
            let listing = session
                .request(session.folder().clone())
                .unwrap()
                .run()
                .unwrap();
            session.receive(listing).unwrap();
            let names: Vec<&str> = session.rows().iter().map(|r| r.name.as_str()).collect();
            assert!(
                names.contains(&spec.pdf_filename.as_str()),
                "missing pdf_filename in {names:?}"
            );
            assert!(
                names.contains(&spec.extensionless_pdf_filename.as_str()),
                "missing extensionless_pdf_filename in {names:?}"
            );
            assert!(
                names.contains(&spec.unknown_filename.as_str()),
                "missing unknown_filename in {names:?}"
            );
            session
        };

        let mut basic_session = check_listing(
            &spec.basic_url,
            WebDavAuth::basic(&spec.username, &spec.password).unwrap(),
        );
        let auto_session = check_listing(
            &spec.digest_url,
            WebDavAuth::auto(&spec.username, &spec.password).unwrap(),
        );
        drop(auto_session);
        let mut digest_session = check_listing(
            &spec.digest_url,
            WebDavAuth::digest(&spec.username, &spec.password).unwrap(),
        );

        // 3. Install signed PDF viewer, verify Basic & Digest PDF + extensionless PDF via
        //    PluginCenter + RenewingReader + live iris-pdf-worker (pages 3, 80, rotated 2),
        //    disconnect, account switch, disable/revoke/uninstall + restore.
        let trust = LocalTrust::default();
        let pdf_store =
            approve_and_install_probe_pkg(&root, &packages_dir, &trust, &spec.pdf_viewer);
        let mut center = PluginCenter::with_trust(ProfileMode::Normal, trust.clone());
        scan(&mut center, &root);

        let worker_bin = std::env::var_os("IRIS_PDF_WORKER_BIN")
            .map(std::path::PathBuf::from)
            .or_else(|| {
                let exe = std::env::current_exe().ok()?;
                let mut cur = exe.parent()?;
                for _ in 0..5 {
                    let candidate = cur.join(host::WORKER_NAME);
                    if candidate.is_file() {
                        return Some(candidate);
                    }
                    cur = cur.parent()?;
                }
                None
            });
        let engine = worker_bin.filter(|p| p.is_file()).map(|worker| {
            let stage = root.join("pdf-worker-stage");
            fs::create_dir(&stage).unwrap();
            let fake_exe = stage.join(if cfg!(windows) { "iris.exe" } else { "iris" });
            let staged_worker = stage.join(host::WORKER_NAME);
            fs::write(&fake_exe, b"host").unwrap();
            fs::copy(&worker, &staged_worker).unwrap();
            let digest = hex_encode(&content_sha256(&fs::read(&staged_worker).unwrap()));
            fs::write(
                stage.join(host::DIGEST_NAME),
                format!("{digest}  {}\n", host::WORKER_NAME),
            )
            .unwrap();
            let installed = host::verify_sibling(&fake_exe).unwrap();
            PdfEngine::from(Arc::new(installed) as Arc<dyn ApprovedPdfHost>)
        });
        if engine.is_none() {
            assert!(
                std::env::var_os("IRIS_REQUIRE_PDF_WORKER").is_none(),
                "IRIS_REQUIRE_PDF_WORKER set but iris-pdf-worker missing"
            );
        }

        let open_pdf = |center: &mut PluginCenter,
                        session: &mut crate::ui::sources::TestWebDavSession,
                        filename: &str,
                        win: u64| {
            let row = session
                .rows()
                .iter()
                .position(|r| r.name == filename)
                .unwrap();
            let file = session.open(row).unwrap();
            let (mut list, lease, page) = run_viewer_display(
                center,
                Origin::Authorized(file.source, file.title),
                win,
                &spec.pdf_viewer.plugin_id,
            )?;
            assert!(matches!(page, ViewerResult::Display { .. }));
            let pdf_lease = center.take_pdf_lease(KEY, &lease, &list.offers[list.row])?;
            let size = list.selection.input.size();
            let expires = list.selection.input.expires().min(pdf_lease.expires);
            let source = list
                .selection
                .take_authorized_source()
                .ok_or(super::super::CHANGED)?;
            Ok::<_, &'static str>((pdf_lease, source, size, expires))
        };

        // Basic PDF + extensionless PDF open cleanly.
        for (win, name) in [
            (401u64, spec.pdf_filename.as_str()),
            (402u64, spec.extensionless_pdf_filename.as_str()),
        ] {
            let (lease, src, size, exp) =
                open_pdf(&mut center, &mut basic_session, name, win).unwrap();
            assert!(center.viewer_lease_current(&lease));
            let view =
                DocumentView::open(src.grant(ReadPurpose::Open, 0..size, exp).unwrap()).unwrap();
            drop(view);
            src.revoke_all();
            assert!(center.release_viewer_lease(&lease));
        }

        // Digest PDF dual-window pages 3 & 80 + rotated page 2, then disconnect revokes both.
        let (lease1, src1, size1, exp1) =
            open_pdf(&mut center, &mut digest_session, &spec.pdf_filename, 403).unwrap();
        let (lease2, src2, size2, exp2) =
            open_pdf(&mut center, &mut digest_session, &spec.pdf_filename, 404).unwrap();
        let mut win1 =
            DocumentView::open(src1.grant(ReadPurpose::Open, 0..size1, exp1).unwrap()).unwrap();
        let mut win2 =
            DocumentView::open(src2.grant(ReadPurpose::Open, 0..size2, exp2).unwrap()).unwrap();
        if let Some(engine) = &engine {
            let show = |view: &mut DocumentView, num: u32| {
                let req = view.request(PageTarget::Number(num))?;
                let res = engine.render(&req);
                view.commit(req.finish(res))
            };
            if let Err(err) = show(&mut win1, 3) {
                if !(err == DocumentError::Render
                    && host::allow_missing_system_pdf_backend_in_tests())
                {
                    panic!("Digest PDF page 3 failed: {err:?}");
                }
            } else {
                show(&mut win2, 80).unwrap();
                assert_eq!(win1.page().unwrap().page, 3);
                assert_eq!(
                    win1.page().unwrap().text,
                    PageText::Extracted("Page 3".into())
                );
                assert_eq!(win2.page().unwrap().page, 80);
                assert_eq!(
                    win2.page().unwrap().text,
                    PageText::Extracted("Page 80".into())
                );
                show(&mut win1, 2).unwrap();
                assert_eq!(
                    (win1.page().unwrap().width, win1.page().unwrap().height),
                    (1024, 2048)
                );
                assert_eq!(win2.page().unwrap().page, 80);
            }
        }
        digest_session.revoke();
        assert!(win1.page().is_none() && win2.page().is_none());
        assert_eq!(
            win1.request(PageTarget::First).err(),
            Some(DocumentError::Read(ReadError::Revoked))
        );
        assert_eq!(
            win2.request(PageTarget::First).err(),
            Some(DocumentError::Read(ReadError::Revoked))
        );
        assert!(center.release_viewer_lease(&lease1));
        assert!(center.release_viewer_lease(&lease2));

        // Account switch / reconnect + plugin disable, revoke, uninstall, restore.
        let mut digest_session2 = check_listing(
            &spec.digest_url,
            WebDavAuth::digest(&spec.username, &spec.password).unwrap(),
        );
        let (lease3, src3, _, _) =
            open_pdf(&mut center, &mut digest_session2, &spec.pdf_filename, 405).unwrap();
        let snap = center.snapshot(ProfileMode::Normal, Filters::default(), Some(&lease3.owner));
        assert!(center.apply(ProfileMode::Normal, &snap, Change::Disable));
        assert!(!center.viewer_lease_current(&lease3));
        src3.revoke_all();
        center.release_viewer_lease(&lease3);

        let (lease4, src4, _, _) =
            open_pdf(&mut center, &mut digest_session2, &spec.pdf_filename, 406).unwrap();
        let snap2 = center.snapshot(ProfileMode::Normal, Filters::default(), Some(&lease4.owner));
        assert!(center.apply(
            ProfileMode::Normal,
            &snap2,
            Change::Revoke(Capability::ReadSelectedResource)
        ));
        assert!(!center.viewer_lease_current(&lease4));
        src4.revoke_all();
        center.release_viewer_lease(&lease4);

        let selected_pdf = pdf_store
            .selected(&spec.pdf_viewer.plugin_id)
            .unwrap()
            .unwrap();
        pdf_store.uninstall(&selected_pdf).unwrap();
        scan(&mut center, &root);
        assert_eq!(
            open_pdf(&mut center, &mut digest_session2, &spec.pdf_filename, 407).err(),
            Some(EMPTY)
        );
        // Listing still works after PDF viewer uninstall.
        let relist = digest_session2
            .request(digest_session2.folder().clone())
            .unwrap()
            .run()
            .unwrap();
        digest_session2.receive(relist).unwrap();
        // Restore PDF viewer.
        approve_and_install_probe_pkg(&root, &packages_dir, &trust, &spec.pdf_viewer);
        scan(&mut center, &root);
        let (restored, restored_src, _, _) =
            open_pdf(&mut center, &mut digest_session2, &spec.pdf_filename, 408).unwrap();
        assert!(center.viewer_lease_current(&restored));
        restored_src.revoke_all();
        assert!(center.release_viewer_lease(&restored));

        // 4. Optional external-author package verification (M3-2j / V04).
        if let Some(ext) = &spec.external {
            let local_path = std::path::PathBuf::from(&ext.local_file)
                .canonicalize()
                .unwrap();
            let local_before = fs::read(&local_path).unwrap();
            let ext_store = approve_and_install_probe_pkg(&root, &packages_dir, &trust, &ext.spec);
            scan(&mut center, &root);

            // Local file open + display assertion + optional paging.
            let (local_list, local_lease, local_page) = run_viewer_display(
                &mut center,
                Origin::Local(local_path.clone()),
                501,
                &ext.spec.plugin_id,
            )
            .unwrap();
            let local_text =
                presentation::page_text(&ext.spec.plugin_id, &ext.spec.version, &local_page)
                    .unwrap();
            assert!(
                local_text.contains(&ext.expect_substr),
                "local output missing {:?}: {local_text}",
                ext.expect_substr
            );
            assert!(center.release_activation(&local_lease.id));
            if let ViewerResult::Display {
                next: Some(next_loc),
                ..
            } = local_page
            {
                let (page2_lease, pending2) =
                    local_list.start(&mut center, KEY, Some(next_loc)).unwrap();
                let ready2 = futures::executor::block_on(pending2.recv()).unwrap();
                let page2 = center
                    .finish_viewer(
                        KEY,
                        &page2_lease,
                        &local_list.offers[local_list.row],
                        &local_list.selection.input,
                        ready2,
                    )
                    .unwrap();
                assert!(matches!(page2, ViewerResult::Display { .. }));
                assert!(center.release_activation(&page2_lease.id));
            }

            // Authenticated Digest WebDAV open + dual-window isolation + zero credential leak.
            let remote_row = digest_session2
                .rows()
                .iter()
                .position(|r| r.name == ext.remote_filename)
                .expect("remote_filename in authenticated WebDAV listing");
            let remote_a = digest_session2.open(remote_row).unwrap();
            let remote_b = digest_session2.open(remote_row).unwrap();
            let (list_a, lease_a, page_a) = run_viewer_display(
                &mut center,
                Origin::Authorized(remote_a.source, remote_a.title),
                502,
                &ext.spec.plugin_id,
            )
            .unwrap();
            let (list_b, lease_b, page_b) = run_viewer_display(
                &mut center,
                Origin::Authorized(remote_b.source, remote_b.title),
                503,
                &ext.spec.plugin_id,
            )
            .unwrap();
            for page in [&page_a, &page_b] {
                let text =
                    presentation::page_text(&ext.spec.plugin_id, &ext.spec.version, page).unwrap();
                assert!(
                    text.contains(&ext.expect_substr),
                    "remote output missing {:?}: {text}",
                    ext.expect_substr
                );
                assert!(!text.contains(&spec.password));
                assert!(!text.contains("Authorization"));
            }
            // Dual-window isolation: dropping list_a leaves list_b live.
            assert!(center.release_activation(&lease_a.id));
            drop(list_a);
            assert!(list_b.current(&center, KEY).is_some());
            assert!(center.release_activation(&lease_b.id));

            // Permission denial + disable + uninstall + restore.
            let (deny_lease, deny_pending) = list_b.start(&mut center, KEY, None).unwrap();
            let deny_ready = futures::executor::block_on(deny_pending.recv()).unwrap();
            let ext_owner = list_b.offers[list_b.row].owner().clone();
            let snap_ext =
                center.snapshot(ProfileMode::Normal, Filters::default(), Some(&ext_owner));
            assert!(center.apply(
                ProfileMode::Normal,
                &snap_ext,
                Change::Revoke(Capability::ReadSelectedResource)
            ));
            assert!(
                center
                    .finish_viewer(
                        KEY,
                        &deny_lease,
                        &list_b.offers[list_b.row],
                        &list_b.selection.input,
                        deny_ready,
                    )
                    .is_err()
            );
            center.release_activation(&deny_lease.id);

            let (dis_lease, dis_pending) = list_b.start(&mut center, KEY, None).unwrap();
            let dis_ready = futures::executor::block_on(dis_pending.recv()).unwrap();
            let snap_dis =
                center.snapshot(ProfileMode::Normal, Filters::default(), Some(&ext_owner));
            assert!(center.apply(ProfileMode::Normal, &snap_dis, Change::Disable));
            assert!(
                center
                    .finish_viewer(
                        KEY,
                        &dis_lease,
                        &list_b.offers[list_b.row],
                        &list_b.selection.input,
                        dis_ready,
                    )
                    .is_err()
            );
            center.release_activation(&dis_lease.id);

            let sel_ext = ext_store.selected(&ext.spec.plugin_id).unwrap().unwrap();
            ext_store.uninstall(&sel_ext).unwrap();
            scan(&mut center, &root);
            assert_eq!(
                run_viewer_display(
                    &mut center,
                    Origin::Local(local_path.clone()),
                    504,
                    &ext.spec.plugin_id,
                )
                .err(),
                Some(EMPTY)
            );
            // Local file untouched & WebDAV listing intact after uninstall.
            assert_eq!(fs::read(&local_path).unwrap(), local_before);
            let relist2 = digest_session2
                .request(digest_session2.folder().clone())
                .unwrap()
                .run()
                .unwrap();
            digest_session2.receive(relist2).unwrap();

            // Restore external viewer and verify clean open again.
            approve_and_install_probe_pkg(&root, &packages_dir, &trust, &ext.spec);
            scan(&mut center, &root);
            let (_rest_list, rest_lease, rest_page) = run_viewer_display(
                &mut center,
                Origin::Local(local_path),
                505,
                &ext.spec.plugin_id,
            )
            .unwrap();
            let rest_text =
                presentation::page_text(&ext.spec.plugin_id, &ext.spec.version, &rest_page)
                    .unwrap();
            assert!(rest_text.contains(&ext.expect_substr));
            assert!(center.release_activation(&rest_lease.id));
        }

        basic_session.revoke();
        digest_session2.revoke();
        center.take_runner().shutdown().unwrap();
    }
}
