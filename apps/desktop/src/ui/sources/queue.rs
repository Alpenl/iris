//! Session-scoped remote queue grants.
//! Enqueuing an authorized remote row registers only its opaque `ResourceId`
//! in `LibraryIndex` (`Location::Remote`, zero URLs or credentials) and inserts
//! the resulting `MediaKey` via `Player::play_next`. Resolving that row stages
//! bytes privately through `media::prepare` and validates `PlaylistGrant::Materialized`.
use super::{
    Desktop, Mode,
    media::{self, SourceRoot},
};
use crate::ui::plugins::SourceLifetime;
use gpui::{Context, Window};
use iris_app::{
    Phase,
    playlist::{MAX_PLAYLIST_ROWS, PlaylistGrant, PlaylistRequest},
    resources::{ReadError, ReadHandle, ReadPurpose, ReadSource},
    resume::{MediaKey, ProfileId},
};
use iris_base::rt::CancelToken;
use iris_data::library::LibraryIndex;
use std::{collections::HashMap, rc::Rc, sync::Arc, time::Instant};

#[derive(Clone)]
pub(in crate::ui) struct QueuedRemote {
    pub(super) source: Rc<ReadSource>,
    pub(super) size: u64,
    pub(super) expires: Instant,
    pub(super) title: String,
    source_id: u64,
    _provider: Arc<SourceLifetime>,
    cancel: CancelToken,
}

impl QueuedRemote {
    pub(in crate::ui) fn grant(&self) -> Result<ReadHandle, ReadError> {
        if self.cancel.is_cancelled() || Instant::now() >= self.expires {
            return Err(ReadError::Revoked);
        }
        self.source
            .grant(ReadPurpose::Open, 0..self.size, self.expires)
    }

    /// Only hand off the playlist request once all asynchronous reads
    /// and their grants still belong to this window and profile session.
    fn resolve(
        self,
        session: u64,
        profile: Option<(u64, u64)>,
        request: &PlaylistRequest,
        input: media::Input,
        explicit_user: bool,
        switch: impl FnOnce(&PlaylistRequest, PlaylistGrant) -> Option<iris_app::OpenRequest>,
    ) -> Option<media::QueuedRemote> {
        let key = request.media();
        let profile = profile.filter(|p| *p == (key.profile.0, session))?;
        let withdrawal = media::queued_withdrawal(&self.source, &input)?;
        if self.cancel.is_cancelled() || Instant::now() >= self.expires {
            return None;
        }
        let grant = PlaylistGrant::Materialized {
            identity: *self.source.identity(),
            path: input.path.clone(),
        };
        Some(media::QueuedRemote {
            request: switch(request, grant)?,
            key,
            profile,
            input,
            withdrawal,
            expires: self.expires,
            title: self.title,
            explicit_user,
        })
    }
}

/// Window-local, memory-only table of authorized remote rows explicitly
/// enqueued into the active playback queue. Cleared on profile switch,
/// source disconnect, window close, or lease expiry.
#[derive(Default)]
pub(in crate::ui) struct RemoteQueue {
    scope: Option<(u64, u64)>,
    source_tokens: HashMap<u64, CancelToken>,
    entries: HashMap<MediaKey, QueuedRemote>,
}

impl RemoteQueue {
    pub(in crate::ui) fn clear(&mut self) {
        for (_, token) in self.source_tokens.drain() {
            token.cancel();
        }
        for (_, entry) in self.entries.drain() {
            entry.cancel.cancel();
            entry.source.revoke_all();
        }
        self.scope = None;
    }

    pub(super) fn revoke_source(&mut self, source_id: u64) {
        if let Some(token) = self.source_tokens.remove(&source_id) {
            token.cancel();
        }
        self.entries.retain(|_, entry| {
            if entry.source_id == source_id {
                entry.cancel.cancel();
                entry.source.revoke_all();
                false
            } else {
                true
            }
        });
    }

    pub(super) fn source_token(&mut self, scope: (u64, u64), source_id: u64) -> CancelToken {
        if self.scope != Some(scope) {
            self.clear();
            self.scope = Some(scope);
        }
        self.source_tokens
            .get(&source_id)
            .cloned()
            .unwrap_or_default()
    }

    fn enqueue(
        &mut self,
        player: &mut iris_app::Player,
        load: iris_app::LoadId,
        scope: (u64, u64),
        key: MediaKey,
        entry: QueuedRemote,
    ) -> bool {
        let now = Instant::now();
        self.entries.retain(|_, current| {
            if now >= current.expires {
                // The deadline belongs to the whole source session.
                current.cancel.cancel();
            }
            !current.cancel.is_cancelled() && !current.source.is_revoked()
        });
        self.source_tokens.retain(|_, token| !token.is_cancelled());
        if self.scope != Some(scope)
            || entry.cancel.is_cancelled()
            || entry.source.is_revoked()
            || now >= entry.expires
            || (self.entries.len() >= MAX_PLAYLIST_ROWS && !self.entries.contains_key(&key))
            || player.play_next(load, ProfileId(scope.0), &[key]).is_err()
        {
            return false;
        }
        // Commit the grant only once Play Next accepts this load. Failed
        // duplicates must leave the previously queued reader intact.
        self.source_tokens
            .insert(entry.source_id, entry.cancel.clone());
        self.entries.insert(key, entry);
        true
    }

    pub(in crate::ui) fn lookup(&self, scope: (u64, u64), key: MediaKey) -> Option<QueuedRemote> {
        if self.scope != Some(scope) {
            return None;
        }
        let entry = self.entries.get(&key)?;
        if entry.cancel.is_cancelled()
            || entry.source.is_revoked()
            || Instant::now() >= entry.expires
        {
            return None;
        }
        Some(entry.clone())
    }
}

impl Drop for RemoteQueue {
    fn drop(&mut self) {
        self.clear();
    }
}

impl Desktop {
    pub(super) fn can_enqueue_source_row(&self) -> bool {
        self.mode == Mode::Normal
            && self.library_available()
            && self.player.phase() != Phase::Closed
            && self.player.phase() != Phase::Opening
            && self.command_owner().is_some()
            && self.player.queue_target().is_some()
    }

    pub(super) fn enqueue_source_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let a = self.appearance;
        let Some(client) = self
            .profile
            .clone()
            .filter(|_| self.can_enqueue_source_row())
        else {
            if let Some(panel) = &mut self.sources {
                panel.notice = Some(a.label(
                    "请先打开本地播放队列，再将已授权的远端项目加入下一首播放。",
                    "Open a local playback queue first before queuing an authorized remote item.",
                ));
                panel.mount(window, cx);
            }
            return;
        };
        let Some(load) = self.command_owner() else {
            return;
        };
        let scope = (client.profile_id(), client.session_id());
        let Some(panel) = &mut self.sources else {
            return;
        };
        let is_manifest = panel.manifest_selected();
        let (Some(session), Some(index)) = (&mut panel.session, panel.selected) else {
            return;
        };
        if !media::offered(session, index) || is_manifest {
            panel.notice = Some(a.label(
                "仅支持将 32 MiB 以内且版本明确的单个媒体文件加入播放队列。",
                "Only versioned single media files up to 32 MiB can be queued.",
            ));
            panel.mount(window, cx);
            return;
        }
        let Some(lease) = &panel.provider else { return };
        let provider = lease.lifetime.clone();
        let source_id = session.id();
        let queue_cancel = self.remote_queue.source_token(scope, source_id);
        let file = match session.open_with_cancel(index, &queue_cancel) {
            Ok(file) => file,
            Err(error) => {
                panel.notice = Some(super::message(error, a.english()));
                panel.mount(window, cx);
                return;
            }
        };
        let identity = *file.source.identity();
        let title = file.title.clone();
        let reg_title = title.clone();
        let source = Rc::new(file.source);
        let size = file.size;
        let expires = file.expires;
        let work = cx.background_executor().spawn(async move {
            let pending = client
                .submit(move |db| {
                    let mut index = LibraryIndex::open(db).map_err(|_| ())?;
                    let base = index.revision();
                    index
                        .observe_remote(db, base, identity, reg_title)
                        .map_err(|_| ())
                })
                .map_err(|_| ())?;
            pending.recv().await.map_err(|_| ())?
        });
        panel.loading = Some(cx.spawn_in(window, async move |weak, cx| {
            let result = work.await;
            let _ = weak.update_in(cx, |host, window, cx| {
                let a = host.appearance;
                let Some(panel) = host.sources.as_mut().filter(|panel| {
                    panel.session.as_ref().is_some_and(|s| s.id() == source_id)
                        && panel.selected == Some(index)
                        && panel.loading.is_some()
                }) else {
                    source.revoke_all();
                    return;
                };
                panel.loading = None;
                if queue_cancel.is_cancelled()
                    || source.is_revoked()
                    || Instant::now() >= expires
                    || host.source_profile() != Some(scope)
                    || host.mode != Mode::Normal
                    || host.command_owner() != Some(load)
                {
                    source.revoke_all();
                    return;
                }
                let finish = |host: &mut Desktop,
                              window: &mut Window,
                              cx: &mut Context<Desktop>,
                              zh: &'static str,
                              en: &'static str| {
                    if let Some(panel) = &mut host.sources {
                        panel.notice = Some(a.label(zh, en));
                        panel.mount(window, cx);
                    }
                };
                let Ok(key) = result else {
                    source.revoke_all();
                    finish(
                        host,
                        window,
                        cx,
                        "无法在当前资料库登记此远端项目，未加入队列。",
                        "Could not register this remote item in the library.",
                    );
                    return;
                };
                if !host.remote_queue.enqueue(
                    &mut host.player,
                    load,
                    scope,
                    key,
                    QueuedRemote {
                        source: source.clone(),
                        size,
                        expires,
                        title,
                        source_id,
                        _provider: provider,
                        cancel: queue_cancel,
                    },
                )
                {
                    source.revoke_all();
                    finish(
                        host,
                        window,
                        cx,
                        "播放队列已变化或已满，未加入下一首播放。",
                        "Playback queue changed or is full; item was not queued.",
                    );
                    return;
                }
                finish(
                    host,
                    window,
                    cx,
                    "已加入下一首播放。关闭浏览只保留匿名队列授权。断开、停用插件、切换资料或到期后撤销。",
                    "Added to Play Next. Only anonymous queue access survives closing. Disconnecting, disabling the plugin, switching profiles or expiry revokes it.",
                );
            });
        }));
        panel.mount(window, cx);
    }

    /// Resolve a `PlaylistRequest` backed by an authorized `RemoteQueue` grant.
    /// Stages verified media bytes into the session private temp directory and
    /// opens them through `Player::resolve_playlist(PlaylistGrant::Materialized)`.
    pub(in crate::ui) fn resolve_remote_queue(
        &mut self,
        request: PlaylistRequest,
        entry: QueuedRemote,
        explicit_user: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let a = self.appearance;
        let key = request.media();
        let Some(client) = self
            .profile
            .clone()
            .filter(|p| self.library_available() && p.profile_id() == key.profile.0)
        else {
            self.reject_playlist_request(&request, window, cx);
            self.message = Some(a.label(
                "当前资料无法访问此远端媒体",
                "This profile cannot access this remote media.",
            ));
            cx.notify();
            return;
        };
        let Some(root) = cx
            .try_global::<SourceRoot>()
            .and_then(|root| root.for_window(self.mode))
        else {
            self.reject_playlist_request(&request, window, cx);
            self.message = Some(a.label(
                "当前窗口没有可用的私有临时目录，无法播放远端队列项目。",
                "No private session temp directory is available for queued remote playback.",
            ));
            cx.notify();
            return;
        };
        let Ok(grant) = entry.grant() else {
            self.reject_playlist_request(&request, window, cx);
            self.message = Some(a.label(
                "远端队列项目的授权已到期或撤销，请重新授权。",
                "Queued remote item authorization expired or was revoked.",
            ));
            cx.notify();
            return;
        };
        let session = client.session_id();
        let token_req = crate::library::Request::default();
        let token = token_req.token();
        let cancel = token.clone();
        self.inputs.resolving = Some(token_req);
        self.message = Some(a.label("正在准备远端队列项目…", "Preparing queued remote item…"));
        cx.notify();
        let work = cx.background_executor().spawn(async move {
            let input = media::prepare_direct(root, grant).map_err(Err)?;
            if cancel.is_cancelled() {
                return Err(Ok(()));
            }
            let pending = client
                .submit(move |db| LibraryIndex::open(db).map_err(|_| ()))
                .map_err(|_| Ok(()))?;
            let index = pending
                .recv()
                .await
                .map_err(|_| Ok(()))?
                .map_err(|_| Ok(()))?;
            Ok((input, index))
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = work.await;
            let _ = view.update_in(cx, |view, window, cx| {
                let a = view.appearance;
                if !view
                    .inputs
                    .resolving
                    .as_ref()
                    .is_some_and(|g| g.owns(&token))
                {
                    view.reject_playlist_request(&request, window, cx);
                    return;
                }
                view.inputs.resolving = None;
                if !view.player.awaiting_playlist(&request) || !view.library_available() {
                    view.reject_playlist_request(&request, window, cx);
                    view.stop_slideshow(window, cx);
                    return;
                }
                let resolved = result
                    .map_err(|err| match err {
                        Err(e) => e.message(a.english()),
                        Ok(()) => a.label(
                            "远端媒体授权或资料库已更改，请重新选择。",
                            "Remote media access or library changed. Select again.",
                        ),
                    })
                    .and_then(|(input, index)| {
                        entry
                            .resolve(
                                session,
                                view.source_profile(),
                                &request,
                                input,
                                explicit_user,
                                |request, grant| {
                                    view.checkpoint_progress(cx);
                                    view.player
                                        .resolve_playlist(request, index.view(), grant)
                                        .ok()
                                },
                            )
                            .ok_or_else(|| {
                                a.label(
                                    "队列、来源授权或媒体版本已更改，请重新选择。",
                                    "Queue, source access or media changed. Select again.",
                                )
                            })
                    });
                match resolved {
                    Ok(queued) => {
                        view.gallery
                            .follow(view.inputs.gallery_target(&view.player));
                        view.start_queued_remote(queued, window, cx);
                    }
                    Err(msg) => {
                        view.reject_playlist_request(&request, window, cx);
                        view.stop_slideshow(window, cx);
                        view.message = Some(msg);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::ProfileWorker;
    use futures::executor::block_on;
    use iris_app::{
        LocalBatch, LocalInput, Player, QueueAction, QueueStep, State,
        playlist::m3u,
        resources::{ReadSource, ResourceId},
    };
    use iris_data::ProfileMode;
    use std::time::Duration;

    fn wav_bytes() -> Vec<u8> {
        let mut pcm = b"RIFF".to_vec();
        pcm.extend_from_slice(&44u32.to_le_bytes());
        pcm.extend_from_slice(
            b"WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data",
        );
        pcm.extend_from_slice(&8u32.to_le_bytes());
        pcm.extend_from_slice(&[0u8; 8]);
        pcm
    }

    #[test]
    fn remote_queue_enqueue_preserves_duplicate_local_rows_play_next_return_and_m3u_privacy() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let a = root.join("clip_a.mp4");
        let b = root.join("clip_b.mp4");
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();

        let (worker, profile_id, remote_key, index) = block_on(async {
            let worker = ProfileWorker::start(root.clone(), ProfileMode::Normal)
                .await
                .unwrap();
            let client = worker.client();
            let profile_id = client.profile_id();
            let id = ResourceId {
                profile: profile_id,
                account: 0,
                source: 42,
                object: 9,
                revision: 1,
                representation: 0,
            };
            let (remote_key, index) = client
                .submit(move |db| {
                    let mut index = LibraryIndex::open(db).unwrap();
                    let base = index.revision();
                    let key = index
                        .observe_remote(db, base, id, "remote_track.wav".into())
                        .unwrap();
                    (key, index)
                })
                .unwrap()
                .recv()
                .await
                .unwrap();
            (worker, profile_id, remote_key, index)
        });

        // Main local queue with duplicate rows [A, B, A].
        let batch = LocalBatch::route([
            LocalInput::File(a.clone()),
            LocalInput::File(b.clone()),
            LocalInput::File(a.clone()),
        ]);
        let mut player = Player::default();
        let first = player.open_batch(&batch, 0).unwrap();
        assert!(player.observe(first.id(), State::default()));
        assert_eq!(player.queue_row(), Some(0));

        // Authorized remote grant stored in RemoteQueue and inserted via play_next.
        let mut rq = RemoteQueue::default();
        let scope = (profile_id, 1);
        let cancel = rq.source_token(scope, 42);
        let wav = wav_bytes();
        let source = Rc::new(
            ReadSource::from_bytes(
                ResourceId {
                    profile: profile_id,
                    account: 0,
                    source: 42,
                    object: 9,
                    revision: 1,
                    representation: 0,
                },
                wav.clone().into(),
            )
            .no_store(),
        );
        source.revoke_with(&cancel).unwrap();
        let expires = Instant::now() + Duration::from_secs(60);
        assert!(rq.enqueue(
            &mut player,
            first.id(),
            scope,
            remote_key,
            QueuedRemote {
                source: source.clone(),
                size: wav.len() as u64,
                expires,
                title: "remote_track.wav".into(),
                source_id: 42,
                _provider: Arc::new(SourceLifetime(cancel.clone())),
                cancel,
            },
        ));
        // Advance from row 0 (A) -> resolves the remote interlude!
        let Some(QueueAction::Resolve(req)) = player.step_queue(QueueStep::Next) else {
            panic!("expected remote Play Next resolution");
        };
        assert_eq!(req.media(), remote_key);
        let queued = rq.lookup(scope, remote_key).unwrap();
        let run_scope = crate::startup::Scope::acquire(Mode::Normal).unwrap();
        let scratch = SourceRoot::capture(&run_scope)
            .for_window(Mode::Normal)
            .unwrap();
        // A completed read is not authorization to replace the current
        // player. Revocation, replacement and profile changes happen while
        // the library snapshot is waiting on the profile writer.
        for change in ["revoked", "replaced", "expired", "detached", "switched"] {
            let mut playing = Player::default();
            let active = playing.open_batch(&batch, 0).unwrap();
            assert!(playing.observe(active.id(), State::default()));
            playing
                .play_next(active.id(), ProfileId(profile_id), &[remote_key])
                .unwrap();
            let Some(QueueAction::Resolve(pending)) = playing.step_queue(QueueStep::Next) else {
                panic!("expected an interlude");
            };
            let mut candidate = QueuedRemote {
                source: Rc::new(
                    ReadSource::from_bytes(*source.identity(), wav.clone().into()).no_store(),
                ),
                ..queued.clone()
            };
            let storage = SourceRoot::capture(&run_scope)
                .for_window(Mode::Normal)
                .unwrap();
            let staged = media::prepare_direct(storage, candidate.grant().unwrap()).unwrap();
            let mut profile = Some(scope);
            match change {
                "revoked" => candidate.source.revoke_all(),
                "replaced" => std::fs::write(&staged.path, b"replacement").unwrap(),
                "expired" => candidate.expires = Instant::now(),
                "detached" => profile = None,
                "switched" => profile = Some((scope.0, scope.1 + 1)),
                _ => unreachable!(),
            }
            let mut saved = None;
            let accepted = candidate.resolve(
                scope.1,
                profile,
                &pending,
                staged,
                true,
                |request, grant| {
                    saved = Some(playing.is_current(active.id()));
                    playing.resolve_playlist(request, index.view(), grant).ok()
                },
            );
            assert!(accepted.is_none(), "{change}");
            assert!(playing.reject_playlist(&pending), "{change}");
            assert!(!playing.awaiting_playlist(&pending));
            assert_eq!(saved, None, "{change}");
            assert!(playing.is_current(active.id()), "{change}");
            assert_eq!(playing.phase(), Phase::Playing);
            assert!(playing.follows_batch(&batch));
            assert_eq!(playing.queue_row(), Some(0));
            assert!(
                rq.enqueue(&mut playing, active.id(), scope, remote_key, queued.clone()),
                "a fresh grant must be queueable after {change}"
            );
            let Some(QueueAction::Resolve(fresh)) = playing.step_queue(QueueStep::Next) else {
                panic!("newly authorized insert was lost after {change}");
            };
            assert!(!playing.reject_playlist(&pending));
            assert!(playing.awaiting_playlist(&fresh));
            let fresh_entry = rq.lookup(scope, fresh.media()).unwrap();
            let storage = SourceRoot::capture(&run_scope)
                .for_window(Mode::Normal)
                .unwrap();
            let staged = media::prepare_direct(storage, fresh_entry.grant().unwrap()).unwrap();
            let ready = fresh_entry
                .resolve(
                    scope.1,
                    Some(scope),
                    &fresh,
                    staged,
                    true,
                    |request, grant| playing.resolve_playlist(request, index.view(), grant).ok(),
                )
                .unwrap();
            assert!(playing.observe(
                ready.request.id(),
                State {
                    ended: true,
                    ..State::default()
                }
            ));
            let Some(QueueAction::Open(next)) = playing.advance_on_eof(ready.request.id()) else {
                panic!("failed insert was retained after {change}");
            };
            assert_eq!(next.path(), b);
        }
        let staged = media::prepare_direct(scratch, queued.grant().unwrap()).unwrap();
        let ready = queued
            .resolve(
                scope.1,
                Some(scope),
                &req,
                staged,
                true,
                |request, grant| {
                    assert!(player.is_current(first.id()));
                    player.resolve_playlist(request, index.view(), grant).ok()
                },
            )
            .unwrap();
        let (open_remote, staged) = (&ready.request, &ready.input);
        assert_eq!(open_remote.path(), staged.path);
        assert!(player.observe(open_remote.id(), State::default()));
        assert!(!player.follows_batch(&batch));
        assert_eq!(player.queue_row(), None);

        // Stepping Next after the remote track returns to row 1 (B), then row 2 (duplicate A)!
        let Some(QueueAction::Open(row1)) = player.step_queue(QueueStep::Next) else {
            panic!("expected return to main local queue row 1");
        };
        assert_eq!(row1.path(), b);
        assert!(player.observe(row1.id(), State::default()));
        assert_eq!(player.queue_row(), Some(1));

        let Some(QueueAction::Open(row2)) = player.step_queue(QueueStep::Next) else {
            panic!("expected duplicate row 2 preserved");
        };
        assert_eq!(row2.path(), a);
        assert!(player.observe(row2.id(), State::default()));
        assert_eq!(player.queue_row(), Some(2));

        // Exporting a playlist containing the remote key or staged temp file strips
        // remote/temp/credentialed URLs from M3U8.
        let mut list = iris_app::playlist::Playlist::new(
            ProfileId(profile_id),
            iris_app::playlist::PlaylistId(1),
            "Mixed".into(),
        )
        .unwrap();
        let version = list.version();
        list.insert_before(
            version,
            None,
            vec![iris_app::playlist::Track {
                media: remote_key,
                title: Some("remote_track.wav".into()),
            }],
        )
        .unwrap();
        let out_m3u = root.join("mixed.m3u8");
        let export_temp = m3u::export_m3u8(&out_m3u, &list, |_| {
            Some(m3u::PlaylistLocation::File(staged.path.clone()))
        })
        .unwrap();
        assert_eq!(export_temp.exported, 0);
        assert_eq!(export_temp.skipped, 1);
        assert!(export_temp.bytes.is_empty());

        let export_creds = m3u::export_m3u8(&out_m3u, &list, |_| {
            Some(m3u::PlaylistLocation::PublicHttp(
                "https://user:secret@cdn.example.invalid/clip.wav?sig=1".into(),
            ))
        })
        .unwrap();
        assert_eq!(export_creds.exported, 0);
        assert!(export_creds.bytes.is_empty());

        // A full Play Next list must retain the original grant and drop
        // every failed candidate, including replacement of an existing key.
        for _ in 0..MAX_PLAYLIST_ROWS {
            if player
                .play_next(row2.id(), ProfileId(profile_id), &[remote_key])
                .is_err()
            {
                break;
            }
        }
        let mut another = remote_key;
        another.content.0 += 1;
        let queued = rq
            .lookup(scope, remote_key)
            .expect("the original grant survived playback");
        for key in [remote_key, another] {
            let mut candidate = queued.clone();
            let token = rq.source_token(scope, 43);
            candidate.source_id = 43;
            candidate.cancel = token.clone();
            candidate._provider = Arc::new(SourceLifetime(token.clone()));
            candidate.source = Rc::new(ReadSource::from_bytes(
                *source.identity(),
                wav.clone().into(),
            ));
            assert!(!rq.enqueue(&mut player, row2.id(), scope, key, candidate));
            assert!(token.is_cancelled());
            assert!(!rq.source_tokens.contains_key(&43));
            assert!(rq.lookup(scope, another).is_none());
            assert!(Rc::ptr_eq(
                &rq.lookup(scope, remote_key).unwrap().source,
                &source
            ));
            assert!(queued.grant().is_ok());
        }

        // Disconnecting source or switching profile immediately revokes remote queue grants.
        rq.revoke_source(42);
        assert!(rq.lookup(scope, remote_key).is_none());
        assert_eq!(
            source
                .grant(ReadPurpose::Open, 0..wav.len() as u64, expires)
                .err(),
            Some(ReadError::Revoked)
        );
        assert!(ready.withdrawal.1.try_recv().is_ok());
        drop(ready);
        run_scope.finish().unwrap();
        worker.shutdown().unwrap();
    }
}
