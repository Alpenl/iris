//! Activation is separate from approving a target. The source guest must
//! actually produce a valid query and a complete ordering for each listing.
use super::{
    Action, AuthMode, Desktop, Error, Folder, FolderNav, Mode, Panel, Session, SourceLease,
    SourceOffer, message, resolve_folder_nav,
    session::{Listing, RevokeDispatcher},
};
use crate::platform::credentials::{CredentialVault, SystemVault};
use gpui::{Context, Window};
use iris_base::rt::CancelToken;
use iris_plugin_host::webdav::{SourceInput, SourceOutput};
use std::{sync::Arc, time::Instant};

impl Panel {
    fn holds_source(&self, token: &CancelToken) -> bool {
        self.provider
            .as_ref()
            .is_some_and(|lease| lease.lifetime.0.same_token(token))
    }

    fn source_failed(
        &mut self,
        error: Error,
        english: bool,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        self.disconnect_with_ui(cx);
        self.notice = Some(message(error, english));
        self.mount(window, cx);
    }
}

impl Desktop {
    pub(super) fn enable_source_provider(
        &mut self,
        offer: SourceOffer,
        switch_account: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(profile) = self.source_profile() else {
            return;
        };
        let window_id = self.script_window_id;
        let Some(panel) = &mut self.sources else {
            return;
        };
        let result = self.plugin_center.update(cx, |center, cx| {
            let lease = center.enable_source(profile, window_id, &offer)?;
            cx.notify();
            Ok(lease)
        });
        let lease = match result {
            Ok(lease) => lease,
            Err(error) => {
                panel.source_failed(error, self.appearance.english(), window, cx);
                return;
            }
        };
        let cancel = lease.lifetime.0.clone();
        let ids = lease.sessions.clone();
        let timeout = cx
            .background_executor()
            .timer(lease.expires.saturating_duration_since(Instant::now()));
        panel.provider = Some(lease);
        if switch_account && offer.supports_login {
            panel.auth_mode = AuthMode::Auto;
            let _ = panel.rebuild(cx);
            let focus = panel.username.read(cx).focus.clone();
            window.focus(&focus, cx);
            cx.notify();
        } else {
            panel.mount(window, cx);
        }

        // The session may move out of the browser into a player/gallery.
        // Keep no lease here: dropping the last owner ends the activation.
        let (send, receive) = async_channel::bounded(1);
        let wake = cancel.register_callback(Arc::new(move || {
            let _ = send.try_send(());
        }));
        let center = self.plugin_center.downgrade();
        let watch = cx.observe_in(&self.plugin_center, window, |host, center, _, cx| {
            if let Some(lease) = host.sources.as_ref().and_then(|p| p.provider.as_ref())
                && (!lease.matches_window(host.source_profile(), host.script_window_id)
                    || !center.read(cx).source_current(lease))
            {
                lease.lifetime.0.cancel();
            }
        });
        cx.spawn_in(window, async move |weak, cx| {
            let _watch = watch;
            if let Ok(_wake) = wake {
                let _ = futures::future::select(Box::pin(receive.recv()), timeout).await;
            }
            cancel.cancel();
            let _ = center.update(cx, |center, cx| {
                center.release_source(&ids);
                cx.notify();
            });
            let _ = weak.update_in(cx, |host, window, cx| {
                let Some(panel) = &mut host.sources else {
                    return;
                };
                if !panel.holds_source(&cancel) {
                    return;
                }
                if let Some(id) = panel.session_id() {
                    host.remote_queue.revoke_source(id);
                }
                panel.disconnect_with_ui(cx);
                panel.notice = Some(message(Error::Cancelled, host.appearance.english()));
                if host.document.is_none() && host.viewer_picker.is_none() {
                    panel.mount(window, cx);
                } else {
                    let _ = panel.rebuild(cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn approve_source_provider(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let profile = self.source_profile();
        let Some(panel) = &mut self.sources else {
            return;
        };
        let (Some(review), Some(lease)) = (&panel.review, &mut panel.provider) else {
            return;
        };
        let (endpoint, account) = review.target();
        let token = lease.lifetime.0.clone();
        panel.password.update(cx, |f, cx| f.clear_and_zero(cx));
        let authorization = if lease.matches_window(profile, self.script_window_id) {
            self.plugin_center.update(cx, |center, cx| {
                let result = center.authorize_source(lease, endpoint, account);
                cx.notify();
                result
            })
        } else {
            Err(Error::Cancelled)
        };
        let pending = match authorization {
            Ok(pending) => pending,
            Err(error) => {
                panel.source_failed(error, self.appearance.english(), window, cx);
                return;
            }
        };
        let bg = cx.background_executor().clone();
        panel.loading = Some(cx.spawn_in(window, async move |weak, cx| {
            let ready = pending.recv().await;
            let prepared = weak.update_in(cx, |host, window, cx| {
                let profile = host.source_profile();
                let Some(panel) = &mut host.sources else {
                    return None;
                };
                if !panel.holds_source(&token) || panel.loading.is_none() {
                    return None;
                }
                let step = (|| {
                    let lease = panel.provider.as_ref().ok_or(Error::Cancelled)?;
                    if host.mode != Mode::Normal
                        || !lease.matches_window(profile, host.script_window_id)
                    {
                        return Err(Error::Cancelled);
                    }
                    let ready = ready.map_err(|_| Error::Denied)?;
                    let response = host
                        .plugin_center
                        .update(cx, |center, _| center.finish_source(lease, ready))?;
                    let SourceOutput::Request(query) = response else {
                        return Err(Error::Response);
                    };
                    let review = panel.review.take().ok_or(Error::Cancelled)?;
                    review.prepare_connect(lease, query)
                })();
                match step {
                    Ok(pending_conn) => Some(pending_conn),
                    Err(error) => {
                        panel.loading = None;
                        panel.source_failed(error, host.appearance.english(), window, cx);
                        None
                    }
                }
            });
            let Ok(Some(pending_conn)) = prepared else {
                return;
            };
            let vault: Arc<dyn CredentialVault + Send + Sync> = Arc::new(SystemVault::default());
            let revoke_bg = bg.clone();
            let dispatcher: RevokeDispatcher = Arc::new(move |job| {
                revoke_bg.spawn(async move { job() }).detach();
            });
            // Run OS credential vault I/O strictly off the GPUI main thread.
            let mut connected = Some(
                bg.spawn(async move { pending_conn.connect(vault, Some(dispatcher)) })
                    .await,
            );
            let _ = weak.update_in(cx, |host, window, cx| {
                let Some(result) = connected.take() else {
                    return;
                };
                let profile = host.source_profile();
                let Some(panel) = &mut host.sources else {
                    return;
                };
                if !panel.holds_source(&token) || panel.loading.is_none() {
                    return;
                }
                panel.loading = None;
                let valid = panel.provider.as_ref().is_some_and(|lease| {
                    host.mode == Mode::Normal
                        && lease.matches_window(profile, host.script_window_id)
                });
                if !valid {
                    panel.source_failed(Error::Cancelled, host.appearance.english(), window, cx);
                    return;
                }
                match result {
                    Ok(session) => {
                        let folder = session.folder().clone();
                        panel.session = Some(session);
                        host.read_source(folder, FolderNav::Enter, window, cx);
                    }
                    Err(error) => panel.source_failed(error, host.appearance.english(), window, cx),
                }
            });
        }));
        panel.mount(window, cx);
    }

    fn listing_provider(&self, cursor: (u64, u64)) -> Result<&SourceLease, Error> {
        let panel = self.sources.as_ref().ok_or(Error::Cancelled)?;
        let lease = panel.provider.as_ref().ok_or(Error::Cancelled)?;
        if self.mode != Mode::Normal
            || !lease.matches_window(self.source_profile(), self.script_window_id)
            || panel.session.as_ref().map(Session::listing_id) != Some(cursor)
        {
            return Err(Error::Cancelled);
        }
        Ok(lease)
    }

    pub(super) fn read_source(
        &mut self,
        folder: Folder,
        nav: FolderNav,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.sources.as_ref().and_then(|p| p.session.as_ref()) else {
            return;
        };
        let cursor = session.listing_id();
        let id = session.id();
        let request = self.listing_provider(cursor).and_then(|lease| {
            if !self.plugin_center.read(cx).source_current(lease) {
                return Err(Error::Cancelled);
            }
            session.request(folder)
        });
        let Some(panel) = &mut self.sources else {
            return;
        };
        let request = match request {
            Ok(request) => request,
            Err(error) => {
                self.remote_queue.revoke_source(id);
                panel.source_failed(error, self.appearance.english(), window, cx);
                return;
            }
        };
        let work = cx.background_executor().spawn(async move { request.run() });
        panel.loading = Some(cx.spawn_in(window, async move |weak, cx| {
            let result = async {
                let Listing(folder, rows, cursor) = work.await?;
                let pending = weak
                    .update_in(cx, |host, _, cx| {
                        let lease = host.listing_provider(cursor)?;
                        host.plugin_center.update(cx, |center, _| {
                            center.submit_source(lease, SourceInput::Entries(rows))
                        })
                    })
                    .map_err(|_| Error::Cancelled)??;
                let ready = pending.recv().await.map_err(|_| Error::Denied)?;
                let output = weak
                    .update_in(cx, |host, _, cx| {
                        let lease = host.listing_provider(cursor)?;
                        host.plugin_center
                            .update(cx, |center, _| center.finish_source(lease, ready))
                    })
                    .map_err(|_| Error::Cancelled)??;
                let SourceOutput::Entries(rows) = output else {
                    return Err(Error::Response);
                };
                Ok(Listing(folder, rows, cursor))
            }
            .await;
            let _ = weak.update_in(cx, |host, window, cx| {
                let Some(panel) = &mut host.sources else {
                    return;
                };
                if panel.session.as_ref().map(Session::listing_id) != Some(cursor)
                    || panel.loading.is_none()
                {
                    return;
                }
                panel.loading = None;
                let Some(session) = &mut panel.session else {
                    return;
                };
                match result.and_then(|listing| session.receive(listing)) {
                    Ok(()) => {
                        let (offset, focus_row) =
                            resolve_folder_nav(session.rows(), panel.offset, &nav);
                        panel.offset = offset;
                        if let Some(row) = focus_row {
                            panel.focus_action(Action::Row(row), window, cx);
                            return;
                        }
                        panel.mount(window, cx);
                    }
                    Err(error) => {
                        host.remote_queue.revoke_source(id);
                        panel.source_failed(error, host.appearance.english(), window, cx);
                    }
                }
            });
        }));
        panel.mount(window, cx);
    }
}

#[cfg(test)]
pub(super) mod tests;
