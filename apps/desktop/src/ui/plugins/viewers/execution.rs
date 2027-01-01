//! One user action per page. The runner owns package checks, Wasm execution,
//! range budgets and result validation. GPUI owns selection and delivery.
use super::{
    Action, CHANGED, Candidates, Desktop, Picker, PluginCenter, Profile, Result,
    reading::storage::Slot,
};
use crate::ui::plugins::catalog::Lease;
use gpui::{Context, Entity, Task, Window};
use iris_app::resources::ReadSource;
use iris_base::rt::CancelToken;
use iris_plugin_host::runner::{Pending, Ready, ViewerResult};
use std::{sync::Arc, time::Instant};

const FAILED: &str = "查看器未返回可显示的内容。请核对文件格式、来源与授权，或返回原列表。";

fn revoke_pdf_source(slot: &mut Option<Arc<ReadSource>>) {
    if let Some(source) = slot.take() {
        source.revoke_all();
    }
}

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
        center.inspect(|index, sessions| sessions.iter().any(|s| self.lease.matches(index, s)))
            == Some(true)
    }
}

impl Drop for Active {
    fn drop(&mut self) {
        self.invocation.cancel();
    }
}

impl Action {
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
            .filter(|o| o.viewer().is_some())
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
            Action::LocatePage if self.active.is_some() => {
                Some(self.pending_locate.take().ok_or(CHANGED)?)
            }
            Action::LocatePage => return Err(CHANGED),
            Action::Open if self.active.is_none() => self.pending_locate.take(),
            Action::Open => return Err(CHANGED),
            _ if self.active.is_some() => {
                action.locator(self.active.as_ref().and_then(|a| a.page.as_ref()))?
            }
            _ => return Err(CHANGED),
        };
        self.release_activation(cx);
        self.reading.leave_page();
        let list = self.candidates.as_ref().ok_or(CHANGED)?;
        let (lease, pending) = center.update(cx, |center, cx| {
            let started = list.start(center, self.target.profile, locator);
            cx.notify();
            started
        })?;
        self.active = Some(Active {
            center,
            lease,
            invocation: pending.cancel_token(),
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

    fn selected_local_pkg(&self, center: &PluginCenter) -> Option<(super::input::Local, [u8; 32])> {
        let list = self.candidates.as_ref()?;
        let local = list.selection.local()?;
        let (_, selected, _) = list.current(center, self.target.profile)?;
        Some((local, selected.sha256()))
    }

    fn take_pdf_open(
        &mut self,
        center: &PluginCenter,
        local_src: &mut Option<Arc<ReadSource>>,
    ) -> Result<crate::ui::document::PluginPdfOpen> {
        let active = self.active.as_ref().ok_or(CHANGED)?;
        let list = self.candidates.as_mut().ok_or(CHANGED)?;
        let offer = list
            .offers
            .get(list.row)
            .filter(|o| o.viewer().is_some_and(|s| s.matches(None, b"%PDF-")))
            .ok_or(CHANGED)?;
        let lease = center.take_pdf_lease(self.target.profile, &active.lease, offer)?;
        let title = list.selection.title().to_owned();
        let size = list.selection.input.size();
        let expires = list.selection.input.expires().min(lease.expires);
        let source = match local_src.take() {
            Some(s) => s,
            None => list.selection.take_authorized_source().ok_or(CHANGED)?,
        };
        (!source.is_revoked())
            .then_some(crate::ui::document::PluginPdfOpen {
                lease,
                title,
                source,
                size,
                expires,
            })
            .ok_or(CHANGED)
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
            .and_then(|p| p.candidates.as_ref())
            .and_then(|l| l.offers.get(l.row)?.viewer())
            .is_some_and(|spec| spec.matches(None, b"%PDF-"));
        if action == Action::Open
            && !pdf_viewer
            && self.profile.as_ref().is_none_or(|c| !c.persistent())
            && let Some(mark) = self.viewer_bookmark.as_ref()
            && let Some(picker) = &mut self.viewer_picker
            && picker.pending_locate.is_none()
            && let Some((local, pkg)) = picker.selected_local_pkg(self.plugin_center.read(cx))
            && mark.matches_file_and_viewer(picker.target.profile, local.revision(), pkg)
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
            .map(|l| *l.selection.input.identity());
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
        let local = picker.candidates.as_ref().and_then(|l| l.selection.local());
        let lookup = (!pdf_viewer)
            .then(|| self.profile.as_ref().filter(|c| c.persistent()))
            .flatten()
            .filter(|_| local.is_some())
            .map(|client| {
                let profile = picker.target.profile;
                let slot = picker
                    .selected_local_pkg(self.plugin_center.read(cx))
                    .and_then(|(loc, pkg)| {
                        let mut s = Slot::new(profile, loc.reading_id(profile.0, &pkg)?);
                        if let Some(fid) = loc.file_id(profile.0) {
                            s = s.with_file_meta(fid, pkg, loc.revision_digest());
                        }
                        Some(s)
                    });
                (client.clone(), slot, picker.cancel.clone())
            });
        picker.mount(Action::Back, window, cx);
        cx.spawn_in(window, async move |host, cx| {
            let ready = pending.recv().await.map_err(|_| FAILED);
            let (ready, mut local_pdf_source) = match local.filter(|_| ready.is_ok()) {
                Some(loc) => cx
                    .background_executor()
                    .spawn(async move {
                        loc.verify()?;
                        pdf_viewer
                            .then(|| loc.open_read_source(resource_id.ok_or(CHANGED)?))
                            .transpose()
                    })
                    .await
                    .map_or_else(|e| (Err(e), None), |src| (ready, src)),
                None => (ready, None),
            };
            let displayed = host.update_in(cx, |host, window, cx| {
                let Some(picker) = host.viewer_picker.as_ref().filter(|p| {
                    p.active
                        .as_ref()
                        .is_some_and(|a| a.invocation.same_token(&invocation))
                }) else {
                    revoke_pdf_source(&mut local_pdf_source);
                    return false;
                };
                let current = host.viewer_current(picker, cx);
                let Some(picker) = &mut host.viewer_picker else {
                    revoke_pdf_source(&mut local_pdf_source);
                    return false;
                };
                let result = if current {
                    ready.and_then(|receipt| picker.display(receipt, cx))
                } else {
                    Err(CHANGED)
                };
                match result {
                    Ok(()) if pdf_viewer => {
                        match picker
                            .take_pdf_open(host.plugin_center.read(cx), &mut local_pdf_source)
                        {
                            Ok(open) => {
                                if let Some(mut old) = host.viewer_picker.take() {
                                    old.active = None;
                                    let prior =
                                        old.prior.upgrade().unwrap_or_else(|| host.focus.clone());
                                    window.focus(&prior, cx);
                                }
                                host.open_plugin_pdf(open, window, cx);
                            }
                            Err(error) => {
                                revoke_pdf_source(&mut local_pdf_source);
                                picker.stop(error, window, cx);
                            }
                        }
                        false
                    }
                    Ok(()) => {
                        revoke_pdf_source(&mut local_pdf_source);
                        if std::mem::take(&mut picker.auto_restore_bookmark)
                            && let Some(mark) = host.viewer_bookmark.as_ref()
                            && let Some((loc, package)) =
                                picker.selected_local_pkg(host.plugin_center.read(cx))
                            && let Some(ViewerResult::Display { text, locator, .. }) =
                                picker.active.as_ref().and_then(|a| a.page.as_ref())
                        {
                            let chapter = super::reading::Chapter {
                                profile: picker.target.profile,
                                revision: loc.revision(),
                                package,
                                locator: locator.clone(),
                            };
                            picker
                                .reading
                                .restore(host.appearance, mark, &chapter, text);
                        }
                        if lookup.is_some() {
                            picker.reading.checking(host.appearance);
                        }
                        picker.mount(action, window, cx);
                        true
                    }
                    Err(error) => {
                        revoke_pdf_source(&mut local_pdf_source);
                        picker.stop(error, window, cx);
                        false
                    }
                }
            });
            revoke_pdf_source(&mut local_pdf_source);
            let Some((client, slot, guard)) = lookup.filter(|_| matches!(displayed, Ok(true)))
            else {
                return;
            };
            let bookmark = match slot {
                Some(slot) => slot.read(client, guard).await,
                None => Err(iris_data::db::DbError::Invalid),
            };
            let _ = host.update_in(cx, |host, _, cx| {
                let valid = host.viewer_picker.as_ref().is_some_and(|p| {
                    !p.reading.busy
                        && p.active
                            .as_ref()
                            .is_some_and(|a| a.invocation.same_token(&invocation))
                        && host.viewer_current(p, cx)
                });
                if valid
                    && let Some(picker) = &mut host.viewer_picker
                    && let Some(ViewerResult::Display { locator, .. }) =
                        picker.active.as_ref().and_then(|a| a.page.as_ref())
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
        Candidates, EMPTY, Origin, PluginCenter, Profile, Selection, check_package, presentation,
    };
    use crate::ui::{
        plugins::{Filters, catalog::Change},
        sources::{
            TestMemoryVault as EphemeralVault, assert_auth_required,
            auth_loopback::{AuthWebDavServer, ServerAuthMode},
            listed_session,
        },
    };
    use iris_app::resources::ReadError;
    use iris_base::{rt::CancelToken, text::hex_encode};
    use iris_plugin_host::{
        Capability, ProfileMode,
        catalog::{LocalApproval, LocalTrust},
        grants::Scope,
        install::{InstallStore, ReleaseVerifier},
        runner::ViewerResult,
        webdav::WebDavAuth,
    };
    use std::{
        fs,
        path::Path,
        sync::Arc,
        time::{Duration, Instant, SystemTime},
    };

    const KEY: Profile = (11, 13);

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

    pub(in crate::ui::plugins::viewers) fn install_cards_viewer(
        root: &Path,
        trust: &LocalTrust,
    ) -> InstallStore {
        if trust.verify("vendor.cards-deck", "0.0.1").is_err() {
            let now = SystemTime::now();
            let sums = format!(
                "{}  vendor.cards-deck-v0.0.1.irisplugin\n",
                hex_encode(&CARDS_VIEWER_V1_SHA)
            );
            trust
                .approve(
                    LocalApproval {
                        public_key: CARDS_TEST_PUBLIC_KEY,
                        repository: "vendor/cards-deck".into(),
                        plugin_id: "vendor.cards-deck".into(),
                        version: "0.0.1".into(),
                        sha256: CARDS_VIEWER_V1_SHA,
                        host_version: env!("CARGO_PKG_VERSION").into(),
                        approved_at: now - Duration::from_secs(30),
                        valid_until: now + Duration::from_secs(600),
                        allow_rollback: false,
                    },
                    sums.as_bytes(),
                    &CARDS_VIEWER_V1_SIG,
                )
                .unwrap();
        }
        let dir = root.join("plugins");
        let _ = fs::create_dir(&dir);
        let path = root.join("vendor.cards-deck-v0.0.1.irisplugin");
        fs::write(&path, CARDS_VIEWER_V1).unwrap();
        let store = InstallStore::open(&dir, ProfileMode::Normal).unwrap();
        store
            .install(store.review(&path, trust).unwrap(), trust)
            .unwrap();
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
        while let Some(rem) = deadline.checked_duration_since(Instant::now()) {
            std::thread::park_timeout(rem);
        }
    }

    pub(in crate::ui::plugins::viewers) fn bind_viewer_selection(
        center: &mut PluginCenter,
        key: Profile,
        origin: Origin,
        window: u64,
        expires: Instant,
    ) -> std::result::Result<Selection, &'static str> {
        let view = center.reserve_viewer(key).ok_or(super::super::CHANGED)?;
        origin.prepare(key.0, view)?.bind(
            Scope::normal(key.0, window, view, 0),
            expires,
            &CancelToken::new(),
        )
    }

    pub(in crate::ui::plugins::viewers) fn run_viewer_display(
        center: &mut PluginCenter,
        key: Profile,
        origin: Origin,
        window: u64,
        expires: Instant,
        pick: impl FnOnce(&[iris_plugin_host::catalog::viewers::Offer]) -> Option<usize>,
    ) -> std::result::Result<
        (Candidates, crate::ui::plugins::catalog::Lease, ViewerResult),
        &'static str,
    > {
        let selection = bind_viewer_selection(center, key, origin, window, expires)?;
        let mut list = Candidates::collect(center, key, selection)?;
        list.row = pick(&list.offers).ok_or(EMPTY)?;
        check_package(
            list.current(center, key).ok_or(super::super::CHANGED)?,
            list.selection.local(),
            list.selection.input.token(),
        )?;
        list.checked = true;
        let (lease, pending) = list.start(center, key, None)?;
        let ready =
            futures::executor::block_on(pending.recv()).map_err(|_| super::super::CHANGED)?;
        match center.finish_viewer(
            key,
            &lease,
            &list.offers[list.row],
            &list.selection.input,
            ready,
        ) {
            Ok(page) => Ok((list, lease, page)),
            Err(err) => {
                center.release_activation(&lease.id);
                Err(err)
            }
        }
    }

    fn verify_changes_abort_viewer(
        center: &mut PluginCenter,
        list: &Candidates,
        preferred: Option<&iris_plugin_host::manifest::Registration>,
        changes: &[Change],
    ) {
        for &change in changes {
            let (lease, pending) = list.start(center, KEY, None).unwrap();
            let ready = futures::executor::block_on(pending.recv()).unwrap();
            let snap = center.snapshot(ProfileMode::Normal, Filters::default(), preferred);
            assert!(center.apply(ProfileMode::Normal, &snap, change));
            assert!(
                center
                    .finish_viewer(
                        KEY,
                        &lease,
                        &list.offers[list.row],
                        &list.selection.input,
                        ready
                    )
                    .is_err()
            );
            center.release_activation(&lease.id);
        }
    }

    #[test]
    fn authenticated_webdav_cards_viewer_reads_via_renewing_reader_with_zero_leak_and_full_revocation()
     {
        let cards_payload = b"CARDS1\nSolar System\nEuropa Ocean\nTitan Haze\n";
        let extless_payload = b"CARDS1\nNo Extension Card\n";
        let (secret_user, secret_pass) = ("dav-cards-user", "VerySecret!CardsPass42");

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
            assert_auth_required(&server.dav_url(), None, KEY.0);

            let vault = Arc::new(EphemeralVault::default());
            let mut session = listed_session(&server.dav_url(), auth, KEY.0, vault.clone());
            assert!(
                session.is_authenticated() && session.account() != 0 && session.rows().len() == 2
            );

            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            let trust = LocalTrust::default();
            let store = install_cards_viewer(&root, &trust);
            let mut center = PluginCenter::with_trust(ProfileMode::Normal, trust.clone());
            scan(&mut center, &root);

            for (row, expected_text) in [(0usize, "Solar System"), (1usize, "No Extension Card")] {
                let file = session.open(row).unwrap();
                assert_eq!(file.source.identity().account, session.account());
                let (_list, lease, page) = run_viewer_display(
                    &mut center,
                    KEY,
                    Origin::Authorized(file.source, file.title),
                    100 + row as u64,
                    file.expires,
                    |offers| {
                        assert_eq!(offers.len(), 1);
                        Some(0)
                    },
                )
                .unwrap();
                let text = presentation::page_text("vendor.cards-deck", "0.0.1", &page).unwrap();
                assert!(text.contains(expected_text), "got: {text}");
                for leaked in [secret_user, secret_pass, "http://", "Authorization"] {
                    assert!(!text.contains(leaked));
                }
                assert!(matches!(page, ViewerResult::Display { .. }));
                assert!(center.release_activation(&lease.id));
            }

            let bind_open =
                |c: &mut PluginCenter, s: &mut crate::ui::sources::TestWebDavSession, win, exp| {
                    let f = s.open(0).unwrap();
                    bind_viewer_selection(c, KEY, Origin::Authorized(f.source, f.title), win, exp)
                        .unwrap()
                };
            let sel = bind_open(
                &mut center,
                &mut session,
                110,
                Instant::now() + Duration::from_secs(30),
            );
            let mut reader = sel
                .reader_with_renewal(Duration::from_millis(25), Duration::from_millis(50), 2)
                .unwrap();
            for (wait_ms, off, len, expected, renewals) in [
                (0, 0, 6, &b"CARDS1"[..], 0),
                (35, 7, 5, &b"Solar"[..], 1),
                (35, 13, 6, &b"System"[..], 2),
            ] {
                if wait_ms > 0 {
                    wait_for(Duration::from_millis(wait_ms));
                }
                assert_eq!(
                    (
                        reader.read_at(off, len).unwrap().as_slice(),
                        reader.renewals()
                    ),
                    (expected, renewals)
                );
            }
            wait_for(Duration::from_millis(35));
            assert_eq!(reader.read_at(0, 6), Err(ReadError::Expired));
            assert!(!reader.is_active());

            let exp_sel = bind_open(
                &mut center,
                &mut session,
                111,
                Instant::now() + Duration::from_millis(25),
            );
            let mut exp_reader = exp_sel.reader().unwrap();
            wait_for(Duration::from_millis(40));
            let count_before_expired = server.request_count();
            assert_eq!(exp_reader.read_at(0, 6), Err(ReadError::Expired));
            assert_eq!(server.request_count(), count_before_expired);

            let live_exp = session.open(0).unwrap().expires;
            let live_sel = bind_open(&mut center, &mut session, 112, live_exp);
            let mut list = Candidates::collect(&center, KEY, live_sel).unwrap();
            check_package(
                list.current(&center, KEY).unwrap(),
                None,
                list.selection.input.token(),
            )
            .unwrap();
            list.checked = true;
            verify_changes_abort_viewer(
                &mut center,
                &list,
                None,
                &[
                    Change::Disable,
                    Change::Revoke(Capability::ReadSelectedResource),
                ],
            );

            let mut active_reader = list.selection.reader().unwrap();
            assert_eq!(active_reader.read_at(0, 6).unwrap(), b"CARDS1");
            session.revoke();
            let reqs_at_disconnect = server.request_count();
            assert_eq!(active_reader.read_at(0, 6), Err(ReadError::Revoked));
            assert!(!list.selection.input.current() && list.start(&mut center, KEY, None).is_err());
            assert_eq!(server.request_count(), reqs_at_disconnect);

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
            let mut fresh = listed_session(&server.dav_url(), fresh_auth, KEY.0, vault);
            let fresh_exp = fresh.open(0).unwrap().expires;
            let fresh_sel = bind_open(&mut center, &mut fresh, 113, fresh_exp);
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
        let mut session = listed_session(
            &server.dav_url(),
            WebDavAuth::digest("alice", "pw-1").unwrap(),
            KEY.0,
            Arc::new(EphemeralVault::default()),
        );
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
        source_provider: ProbePackageSpec,
        pdf_viewer: ProbePackageSpec,
        external: Option<ProbeExternalSpec>,
    }

    fn decode_hex_fixed<const N: usize>(hex: &str) -> [u8; N] {
        assert_eq!(hex.len(), N * 2, "invalid hex length");
        std::array::from_fn(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap())
    }

    fn approve_and_install_probe_pkg(
        root: &Path,
        packages_dir: &Path,
        trust: &LocalTrust,
        spec: &ProbePackageSpec,
    ) -> InstallStore {
        let p = Path::new(&spec.release_dir);
        let release_dir = if p.is_absolute() {
            p.to_path_buf()
        } else {
            packages_dir.join(p)
        };
        let archive_path = release_dir.join(&spec.archive);
        let dir = root.join("plugins");
        let _ = fs::create_dir(&dir);
        let store = InstallStore::open(&dir, ProfileMode::Normal).unwrap();
        assert!(matches!(
            store.review(&archive_path, &LocalTrust::default()),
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
        store
            .install(store.review(&archive_path, trust).unwrap(), trust)
            .unwrap();
        store
    }

    fn run_probe_display(
        center: &mut PluginCenter,
        origin: Origin,
        window: u64,
        plugin_id: &str,
    ) -> std::result::Result<
        (Candidates, crate::ui::plugins::catalog::Lease, ViewerResult),
        &'static str,
    > {
        run_viewer_display(
            center,
            KEY,
            origin,
            window,
            Instant::now() + Duration::from_secs(120),
            |offers| offers.iter().position(|o| o.owner().id() == plugin_id),
        )
    }

    #[test]
    #[ignore = "invoked by scripts/probe_batch4_webdav_v02.py with live loopback WebDAV servers and signed .irisplugin packages"]
    fn probe_batch4_external_webdav_v02() {
        use crate::{
            platform::pdf::host,
            ui::sources::{probe_connection, probe_listing},
        };
        use iris_app::{
            document::{DocumentError, DocumentView, PageTarget, PageText},
            resources::ReadPurpose,
        };

        let spec_path = std::env::var_os("IRIS_BATCH4_WEBDAV_SPEC")
            .expect("IRIS_BATCH4_WEBDAV_SPEC must be set");
        let spec: ProbeWebDavSpec = serde_json::from_slice(&fs::read(&spec_path).unwrap()).unwrap();
        let packages_dir = std::path::PathBuf::from(&spec.packages_dir);
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();

        let trust = LocalTrust::default();
        let mut center = PluginCenter::with_trust(ProfileMode::Normal, trust.clone());
        assert!(center.source_offers(KEY).is_empty());
        approve_and_install_probe_pkg(&root, &packages_dir, &trust, &spec.source_provider);
        scan(&mut center, &root);
        let source_id = &spec.source_provider.plugin_id;
        let offers = center.source_offers(KEY);
        assert_eq!(offers.len(), 1);
        assert!(offers[0].label.contains(source_id));
        assert!(center.inspect(|_, sessions| sessions.is_empty()).unwrap());
        let vault = Arc::new(EphemeralVault::default());
        for (url, auth) in [
            (&spec.basic_url, None),
            (&spec.digest_url, None),
            (
                &spec.basic_url,
                Some(WebDavAuth::basic(&spec.username, &spec.wrong_password).unwrap()),
            ),
            (
                &spec.digest_url,
                Some(WebDavAuth::digest(&spec.username, &spec.wrong_password).unwrap()),
            ),
        ] {
            let (mut session, lease) = probe_connection(&mut center, KEY, url, auth, vault.clone());
            assert_eq!(
                probe_listing(&mut center, &lease, &mut session),
                Err(iris_plugin_host::webdav::Error::AuthRequired)
            );
            session.revoke();
            center.release_source(&lease.sessions);
        }

        let check_listing = |center: &mut PluginCenter, url: &str, auth: WebDavAuth| {
            let (mut session, lease) =
                probe_connection(center, KEY, url, Some(auth), vault.clone());
            probe_listing(center, &lease, &mut session).unwrap();
            assert!(session.is_authenticated() && session.account() != 0);
            let names: Vec<&str> = session.rows().iter().map(|r| r.name.as_str()).collect();
            for expected in [
                &spec.pdf_filename,
                &spec.extensionless_pdf_filename,
                &spec.unknown_filename,
            ] {
                assert!(
                    names.contains(&expected.as_str()),
                    "missing {expected} in {names:?}"
                );
            }
            (session, lease)
        };

        let (mut basic_session, basic_source) = check_listing(
            &mut center,
            &spec.basic_url,
            WebDavAuth::basic(&spec.username, &spec.password).unwrap(),
        );
        let (mut auto, auto_source) = check_listing(
            &mut center,
            &spec.digest_url,
            WebDavAuth::auto(&spec.username, &spec.password).unwrap(),
        );
        auto.revoke();
        center.release_source(&auto_source.sessions);
        let (mut digest_session, digest_source) = check_listing(
            &mut center,
            &spec.digest_url,
            WebDavAuth::digest(&spec.username, &spec.password).unwrap(),
        );

        let pdf_store =
            approve_and_install_probe_pkg(&root, &packages_dir, &trust, &spec.pdf_viewer);
        scan(&mut center, &root);

        let pdf_stage = crate::platform::pdf::test_pdf_engine_if_available();
        let engine = pdf_stage.as_ref().map(|(_, e, _)| e.clone());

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
            let (mut list, lease, page) = run_probe_display(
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

        for (win, name) in [
            (401u64, spec.pdf_filename.as_str()),
            (402u64, spec.extensionless_pdf_filename.as_str()),
        ] {
            let (lease, src, size, exp) =
                open_pdf(&mut center, &mut basic_session, name, win).unwrap();
            assert!(center.viewer_lease_current(&lease));
            drop(DocumentView::open(src.grant(ReadPurpose::Open, 0..size, exp).unwrap()).unwrap());
            src.revoke_all();
            assert!(center.release_viewer_lease(&lease));
        }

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
                assert_eq!(
                    (win1.page().unwrap().page, &win1.page().unwrap().text),
                    (3, &PageText::Extracted("Page 3".into()))
                );
                assert_eq!(
                    (win2.page().unwrap().page, &win2.page().unwrap().text),
                    (80, &PageText::Extracted("Page 80".into()))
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
        center.release_source(&digest_source.sessions);
        for win in [&mut win1, &mut win2] {
            assert!(win.page().is_none());
            assert_eq!(
                win.request(PageTarget::First).err(),
                Some(DocumentError::Read(ReadError::Revoked))
            );
        }
        assert!(center.release_viewer_lease(&lease1) && center.release_viewer_lease(&lease2));

        let (mut digest_session2, next_digest_source) = check_listing(
            &mut center,
            &spec.digest_url,
            WebDavAuth::digest(&spec.username, &spec.password).unwrap(),
        );
        for (win, change) in [
            (405, Change::Disable),
            (406, Change::Revoke(Capability::ReadSelectedResource)),
        ] {
            let (lease, src, _, _) =
                open_pdf(&mut center, &mut digest_session2, &spec.pdf_filename, win).unwrap();
            let snap = center.snapshot(ProfileMode::Normal, Filters::default(), Some(&lease.owner));
            assert!(
                center.apply(ProfileMode::Normal, &snap, change)
                    && !center.viewer_lease_current(&lease)
            );
            src.revoke_all();
            center.release_viewer_lease(&lease);
        }

        pdf_store
            .uninstall(
                &pdf_store
                    .selected(&spec.pdf_viewer.plugin_id)
                    .unwrap()
                    .unwrap(),
            )
            .unwrap();
        scan(&mut center, &root);
        assert_eq!(
            open_pdf(&mut center, &mut digest_session2, &spec.pdf_filename, 407).err(),
            Some(EMPTY)
        );
        probe_listing(&mut center, &next_digest_source, &mut digest_session2).unwrap();

        approve_and_install_probe_pkg(&root, &packages_dir, &trust, &spec.pdf_viewer);
        scan(&mut center, &root);
        let (restored, restored_src, _, _) =
            open_pdf(&mut center, &mut digest_session2, &spec.pdf_filename, 408).unwrap();
        assert!(center.viewer_lease_current(&restored));
        restored_src.revoke_all();
        assert!(center.release_viewer_lease(&restored));

        if let Some(ext) = &spec.external {
            let local_path = std::path::PathBuf::from(&ext.local_file)
                .canonicalize()
                .unwrap();
            let local_before = fs::read(&local_path).unwrap();
            let ext_store = approve_and_install_probe_pkg(&root, &packages_dir, &trust, &ext.spec);
            scan(&mut center, &root);

            let (local_list, local_lease, local_page) = run_probe_display(
                &mut center,
                Origin::Local(local_path.clone()),
                501,
                &ext.spec.plugin_id,
            )
            .unwrap();
            let local_text =
                presentation::page_text(&ext.spec.plugin_id, &ext.spec.version, &local_page)
                    .unwrap();
            assert!(local_text.contains(&ext.expect_substr), "got: {local_text}");
            assert!(center.release_activation(&local_lease.id));
            if let ViewerResult::Display {
                next: Some(next_loc),
                ..
            } = local_page
            {
                let (p2_lease, pending2) =
                    local_list.start(&mut center, KEY, Some(next_loc)).unwrap();
                let ready2 = futures::executor::block_on(pending2.recv()).unwrap();
                let page2 = center
                    .finish_viewer(
                        KEY,
                        &p2_lease,
                        &local_list.offers[local_list.row],
                        &local_list.selection.input,
                        ready2,
                    )
                    .unwrap();
                assert!(matches!(page2, ViewerResult::Display { .. }));
                assert!(center.release_activation(&p2_lease.id));
            }

            let remote_row = digest_session2
                .rows()
                .iter()
                .position(|r| r.name == ext.remote_filename)
                .unwrap();
            let [remote_a, remote_b] = [0, 1].map(|_| digest_session2.open(remote_row).unwrap());
            let (list_a, lease_a, page_a) = run_probe_display(
                &mut center,
                Origin::Authorized(remote_a.source, remote_a.title),
                502,
                &ext.spec.plugin_id,
            )
            .unwrap();
            let (list_b, lease_b, page_b) = run_probe_display(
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
                    text.contains(&ext.expect_substr)
                        && !text.contains(&spec.password)
                        && !text.contains("Authorization")
                );
            }
            assert!(center.release_activation(&lease_a.id));
            drop(list_a);
            assert!(
                list_b.current(&center, KEY).is_some() && center.release_activation(&lease_b.id)
            );

            let ext_owner = list_b.offers[list_b.row].owner().clone();
            verify_changes_abort_viewer(
                &mut center,
                &list_b,
                Some(&ext_owner),
                &[
                    Change::Revoke(Capability::ReadSelectedResource),
                    Change::Disable,
                ],
            );

            ext_store
                .uninstall(&ext_store.selected(&ext.spec.plugin_id).unwrap().unwrap())
                .unwrap();
            scan(&mut center, &root);
            assert_eq!(
                run_probe_display(
                    &mut center,
                    Origin::Local(local_path.clone()),
                    504,
                    &ext.spec.plugin_id
                )
                .err(),
                Some(EMPTY)
            );
            assert_eq!(fs::read(&local_path).unwrap(), local_before);
            probe_listing(&mut center, &next_digest_source, &mut digest_session2).unwrap();

            approve_and_install_probe_pkg(&root, &packages_dir, &trust, &ext.spec);
            scan(&mut center, &root);
            let (_rest_list, rest_lease, rest_page) = run_probe_display(
                &mut center,
                Origin::Local(local_path),
                505,
                &ext.spec.plugin_id,
            )
            .unwrap();
            assert!(
                presentation::page_text(&ext.spec.plugin_id, &ext.spec.version, &rest_page)
                    .unwrap()
                    .contains(&ext.expect_substr)
            );
            assert!(center.release_activation(&rest_lease.id));
        }

        let index = digest_session2
            .rows()
            .iter()
            .position(|item| item.name == spec.unknown_filename)
            .unwrap();
        let last = digest_session2.open(index).unwrap();
        let reader = last
            .source
            .grant(ReadPurpose::Open, 0..last.size, last.expires)
            .unwrap();
        assert!(center.disable_plugin(ProfileMode::Normal, source_id));
        // Both servers begin their post-withdrawal audit while this process
        // and its stale readers are still alive. Never replace an old mark.
        fs::File::create_new(Path::new(&spec_path).with_extension("disabled")).unwrap();
        assert_eq!(reader.read_at(0, 1), Err(ReadError::Revoked));
        assert!(
            basic_session
                .request(basic_session.folder().clone())
                .is_err()
        );
        assert!(
            digest_session2
                .request(digest_session2.folder().clone())
                .is_err()
        );
        center.release_source(&basic_source.sessions);
        center.release_source(&next_digest_source.sessions);
        basic_session.revoke();
        digest_session2.revoke();
        center.take_runner().shutdown().unwrap();
    }
}
