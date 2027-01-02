use super::*;

impl Desktop {
    pub(super) fn playlist_scope(&self) -> Option<Scope> {
        if !self.library_available() {
            return None;
        }
        let profile = self.profile.as_ref()?;
        Some(Scope {
            profile: profile.profile_id(),
            session: profile.session_id(),
        })
    }

    fn offered_track(&self) -> Option<Offered> {
        if self.gallery_stale() {
            return None;
        }
        let selected = self.gallery.rows.selected()?;
        let row = self
            .gallery
            .source?
            .selected(self.inputs.gallery_source()?, selected)?;
        let path = self
            .inputs
            .gallery_batch()
            .items()
            .get(selected.slot)?
            .path()?;
        Some(Offered {
            row,
            path: path.to_owned(),
        })
    }

    pub(in crate::ui::gallery) fn open_playlists(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(scope) = self.playlist_scope() else {
            return;
        };
        if self.library_scanning() || self.gallery.lists.view.is_some() {
            return;
        }
        let manager = View::new(scope, self.offered_track(), self.command_owner(), cx);
        self.gallery.previews.suspend(window);
        self.gallery.mount = Mount::default();
        self.gallery.lists.view = Some(manager);
        self.submit_list(Job::Catalog, Effect::Browse, window, cx);
    }

    pub(super) fn close_playlists(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_playlist_menu(cx);
        self.gallery.lists.view = None;
        self.gallery.mount = Mount::default();
        self.gallery.focus_list(window, cx);
        cx.notify();
    }

    pub(super) fn list_notice(
        &mut self,
        message: (&'static str, &'static str),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let load = self.command_owner();
        if let Some(view) = self.gallery.lists.view.as_mut() {
            view.status = Some(message);
            view.load = load;
            view.controls(cx);
            window.focus(&view.focus, cx);
            cx.notify();
        }
    }

    pub(super) fn list_action(
        &mut self,
        action: Button,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use Button::*;
        if !self.gallery_enabled() {
            return;
        }
        let Some(view) = &self.gallery.lists.view else {
            return;
        };
        let a = self.appearance;
        if Some(view.scope) != self.playlist_scope() || self.gallery_stale() {
            return self.close_playlists(window, cx);
        }
        if action == Back {
            if view.pending.is_some()
                || (view.name.is_none()
                    && view.review.is_none()
                    && matches!(view.page, Page::Catalog(_)))
            {
                return self.close_playlists(window, cx);
            }
            if view.name.is_some() || view.review.is_some() {
                let load = self.command_owner();
                let view = self.gallery.lists.view.as_mut().unwrap();
                view.reset(load, cx);
                view.status = None;
                window.focus(&view.focus, cx);
                cx.notify();
                return;
            }
            return self.submit_list(Job::Catalog, Effect::Browse, window, cx);
        }
        if view.pending.is_some() || !view.buttons.iter().any(|(button, _)| *button == action) {
            return;
        }
        if matches!(action, Next | Save | Play | Resume)
            && (self.command_owner() != view.load || self.player.phase() == Phase::Opening)
        {
            return self.list_notice(
                (
                    "播放目标已变化，请重新选择",
                    "Playback changed. Select again.",
                ),
                window,
                cx,
            );
        }
        let offered = view.offered.as_ref();
        if matches!(action, Create | Append | New)
            || (action == Next && matches!(view.page, Page::Catalog(_)))
        {
            let Some(current) = self.offered_track() else {
                return self.close_playlists(window, cx);
            };
            if !offered
                .is_some_and(|picked| picked.row == current.row && picked.path == current.path)
            {
                return self.close_playlists(window, cx);
            }
        }
        let (job, effect) = match action {
            Back => return,
            Import | Export | Approve => return self.playlist_file(action, window, cx),
            Refresh => (Job::Catalog, Effect::Browse),
            New => {
                let field = cx.new(|cx| {
                    let mut field = SingleLine::new(
                        Purpose::PlaylistName {
                            english: a.english(),
                        },
                        cx,
                    );
                    field.focus = cx.focus_handle().tab_index(LIST_TAB).tab_stop(true);
                    field
                });
                let view = self.gallery.lists.view.as_mut().unwrap();
                view.focus = field.read(cx).focus.clone();
                view.name = Some(field);
                view.status = None;
                view.mount = Mount::default();
                view.controls(cx);
                window.focus(&view.focus, cx);
                cx.notify();
                return;
            }
            Create => {
                let (Some(name), Some(source)) = (&view.name, offered) else {
                    return;
                };
                let draft = &name.read(cx).draft;
                if draft.mark.is_some() || draft.error.is_some() {
                    return;
                }
                let name = draft.text.trim().to_owned();
                if name.is_empty() || name.contains("://") {
                    return self.list_notice(
                        (
                            "请填写列表名称，不要使用网址",
                            "Enter a name without a URL.",
                        ),
                        window,
                        cx,
                    );
                }
                (Job::Create(name, source.track()), Effect::Created)
            }
            Open => {
                let Page::Catalog(items) = &view.page else {
                    return;
                };
                let Some(item) = items.get(view.cursor) else {
                    return;
                };
                (Job::Open(item.version), Effect::Browse)
            }
            Append => {
                let (Page::List(store), Some(source)) = (&view.page, offered) else {
                    return;
                };
                let version = store.list().version();
                (
                    Job::Append(version, source.track()),
                    Effect::Edited(version, None),
                )
            }
            Up | Down => {
                let (Page::List(store), Some(selection)) = (&view.page, view.selection()) else {
                    return;
                };
                let before = if action == Up {
                    let Some(target) = view.cursor.checked_sub(1) else {
                        return;
                    };
                    Some(store.list().rows()[target].id)
                } else {
                    store.list().rows().get(view.cursor + 2).map(|r| r.id)
                };
                (
                    Job::Move(selection, before),
                    Effect::Edited(selection.version, Some(selection.row)),
                )
            }
            Next => {
                let Some(load) = view.load else {
                    return;
                };
                match &view.page {
                    Page::Catalog(_) => {
                        let Some(source) = offered else {
                            return;
                        };
                        (Job::Catalog, Effect::Next(source.row.media(), load))
                    }
                    Page::List(store) => {
                        let Some(row) = store.list().rows().get(view.cursor) else {
                            return;
                        };
                        (
                            Job::Open(store.list().version()),
                            Effect::Next(row.track.media, load),
                        )
                    }
                }
            }
            Play => {
                let Some(selected) = view.selection() else {
                    return;
                };
                (Job::Open(selected.version), Effect::Play(selected, None))
            }
            Resume => {
                let Page::List(store) = &view.page else {
                    return;
                };
                let Some(checkpoint) = store.checkpoint() else {
                    return;
                };
                (
                    Job::Open(checkpoint.selected.version),
                    Effect::Play(checkpoint.selected, Some(checkpoint)),
                )
            }
            Save => {
                let Page::List(store) = &view.page else {
                    return;
                };
                let Some(checkpoint) = self
                    .player
                    .playlist_checkpoint()
                    .filter(|p| p.selected.version == store.list().version())
                else {
                    return self.list_notice(
                        ("请先播放此列表中的项目", "Play this playlist first."),
                        window,
                        cx,
                    );
                };
                (
                    Job::Save(checkpoint, store.revision()),
                    Effect::Saved(checkpoint),
                )
            }
        };
        self.submit_list(job, effect, window, cx);
    }

    fn submit_list(
        &mut self,
        job: Job,
        effect: Effect,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.profile.clone() else {
            return;
        };
        let Some(view) = &self.gallery.lists.view else {
            return;
        };
        let requested = match effect {
            Effect::Next(key, _) => Some(key),
            Effect::Play(selection, _) => {
                let Page::List(store) = &view.page else {
                    return;
                };
                let Ok(track) = store.list().get(selection) else {
                    return;
                };
                Some(track.media)
            }
            _ => None,
        };
        let source = match &job {
            Job::Create(_, track) | Job::Append(_, track) => {
                view.offered.as_ref().map(|s| (track.media, s.path.clone()))
            }
            Job::Catalog if requested.is_some() => view
                .offered
                .as_ref()
                .map(|s| (s.row.media(), s.path.clone())),
            _ => None,
        };
        let session = view.scope.session;
        if let Some((key, path)) = &source
            && !self.gallery.lists.grants.grant(session, *key, path.clone())
        {
            return self.list_notice(
                (
                    "授权项目过多，请在新窗口打开",
                    "Grant limit reached. Use another window.",
                ),
                window,
                cx,
            );
        }
        if let Some(key) = requested
            && self.gallery.playlist_path(key, session).is_none()
        {
            return self.list_notice(
                (
                    "请返回图库添加原目录，再打开列表",
                    "Add the original folder in Gallery first.",
                ),
                window,
                cx,
            );
        }
        let source = match effect {
            Effect::Next(key, _) => self
                .gallery
                .playlist_path(key, session)
                .map(|path| (key, path)),
            _ => source,
        };
        let request = Request::default();
        let token = request.token();
        let cancel = token.clone();
        let load = self.command_owner();
        self.dismiss_playlist_menu(cx);
        let view = self.gallery.lists.view.as_mut().unwrap();
        view.pending = Some(Pending {
            request,
            effect,
            load,
        });
        view.status = Some(("正在核对列表…", "Checking playlist…"));
        view.controls(cx);
        window.focus(&view.focus, cx);
        cx.notify();
        let task = cx
            .background_executor()
            .spawn(async move { storage::run(client, job, source, cancel).await });
        cx.spawn_in(window, async move |view, cx| {
            let outcome = task.await;
            let _ = view.update_in(cx, |view, window, cx| {
                if view
                    .gallery
                    .lists
                    .view
                    .as_ref()
                    .and_then(|v| v.pending.as_ref())
                    .is_some_and(|pending| pending.request.owns(&token))
                {
                    view.finish_list(outcome, window, cx);
                }
            });
        })
        .detach();
    }
}

impl Desktop {
    pub(super) fn finish_list(
        &mut self,
        outcome: Result<Page, DbError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut view) = self.gallery.lists.view.take() else {
            return;
        };
        let Some(pending) = view.pending.take() else {
            return;
        };
        let focused = view.focused(window) && self.gallery_enabled();
        if self.playlist_scope() != Some(view.scope) || self.gallery.panel.is_none() {
            self.dismiss_playlist_menu(cx);
            if focused {
                self.gallery.focus_list(window, cx);
            }
            cx.notify();
            return;
        }
        let current = self.command_owner();
        let can_play = focused
            && window.is_window_active()
            && window.is_visible()
            && current == pending.load
            && !self.gallery_stale()
            && self.player.phase() != Phase::Opening;
        let changed = Some(("目标已变化，请重新选择", "Target changed. Select again."));
        let conflict = Some((
            "列表已变化，请返回列表目录并刷新",
            "Playlist changed. Go back and refresh.",
        ));
        let mut start = None;
        let mut updated = false;
        view.status = match outcome {
            Err(DbError::Conflict) => conflict,
            Err(DbError::Stale) => Some((
                "文件或资料已变化，请重新添加目录",
                "File or profile changed. Add the folder again.",
            )),
            Err(DbError::Limit) => Some(("列表已达上限", "Playlist limit reached.")),
            Err(DbError::Invalid) => {
                Some(("请核对名称及所选项目", "Check the name and selection."))
            }
            Err(_) => Some(("未能读写列表，请重试", "Could not access playlists. Retry.")),
            Ok(page) => {
                let mut status = None;
                let row_pos = |store: &iris_data::playlist::PlaylistStore, id: RowId| {
                    store.list().rows().iter().position(|r| r.id == id)
                };
                let cursor = match (&page, pending.effect) {
                    (Page::List(store), Effect::Play(selected, saved)) => {
                        if saved.is_some() && saved != store.checkpoint() {
                            status = conflict;
                        } else if can_play {
                            start = match saved {
                                Some(checkpoint) => {
                                    self.player.resume_playlist(store.list(), checkpoint)
                                }
                                None => self.player.play_playlist(store.list(), selected),
                            }
                            .ok();
                            if start.is_none() {
                                status = changed;
                            }
                        } else {
                            status = changed;
                        }
                        None
                    }
                    (_, Effect::Next(key, load)) => {
                        let queued = can_play
                            && current == Some(load)
                            && self.player.play_next(load, key.profile, &[key]).is_ok();
                        status = if queued {
                            Some((
                                "已排为下一项，不写入主列表",
                                "Queued next. The playlist is unchanged.",
                            ))
                        } else {
                            changed
                        };
                        None
                    }
                    (Page::List(store), Effect::Edited(previous, row)) => {
                        // A detached queue belongs to some other source. The
                        // edit still applies to this document, never to that queue.
                        let _ = self.player.update_playlist(previous, store.list());
                        self.cancel_stale_playlist_resolution(window, cx);
                        status = Some(("列表已保存", "Playlist saved."));
                        Some(
                            row.and_then(|id| row_pos(store, id))
                                .unwrap_or_else(|| store.list().rows().len().saturating_sub(1)),
                        )
                    }
                    (Page::List(_), Effect::Created) => {
                        status = Some(("已创建播放列表", "Playlist created."));
                        Some(0)
                    }
                    (Page::List(store), Effect::Saved(position)) => {
                        status = Some(("已保存播放位置", "Playback position saved."));
                        row_pos(store, position.selected.row)
                    }
                    (Page::List(store), Effect::Browse) => Some(
                        store
                            .checkpoint()
                            .and_then(|p| row_pos(store, p.selected.row))
                            .unwrap_or(0),
                    ),
                    (Page::Catalog(items), Effect::Browse) => {
                        let id = match &view.page {
                            Page::Catalog(old) => old.get(view.cursor).map(|s| s.version.id),
                            Page::List(old) => Some(old.list().version().id),
                        };
                        Some(
                            items
                                .iter()
                                .position(|s| Some(s.version.id) == id)
                                .unwrap_or(0),
                        )
                    }
                    _ => {
                        status = changed;
                        None
                    }
                };
                if let Some(cursor) = cursor {
                    if !self.gallery_stale()
                        && let Some(browser) = self.inputs.gallery_source()
                    {
                        self.gallery.lists.grants.admit_list(
                            view.scope,
                            self.inputs.gallery_batch(),
                            browser,
                            &page,
                        );
                    }
                    view.mark_unavailable(&page, self);
                    view.page = page;
                    view.cursor = cursor;
                    updated = true;
                }
                status
            }
        };
        if let Some(request) = start {
            self.close_playlists(window, cx);
            self.begin_named_request(request, window, cx);
            return;
        }
        if updated {
            self.dismiss_playlist_menu(cx);
            view.reset(current, cx);
        } else {
            view.load = current;
            view.controls(cx);
        }
        if focused {
            window.focus(&view.focus, cx);
        }
        self.gallery.lists.view = Some(view);
        cx.notify();
    }

    pub(in crate::ui) fn playlist_row_path(
        &self,
        session: u64,
        media: MediaKey,
    ) -> Option<PathBuf> {
        self.gallery.lists.grants.path(session, media).cloned()
    }

    pub(in crate::ui) fn playlist_context_action(
        &mut self,
        target: PlaylistMenuTarget,
        action: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.gallery.validate_playlist_menu_target(&target) else {
            return;
        };
        let Some(scope) = self.playlist_scope() else {
            return;
        };
        if self.gallery_stale() {
            return;
        }
        let Some(view) = self.gallery.lists.view.as_mut() else {
            return;
        };
        if view.scope != scope {
            return;
        }
        view.cursor = index;
        view.controls(cx);
        let button = match action {
            "play" => Button::Play,
            "up" => Button::Up,
            "down" => Button::Down,
            _ => return,
        };
        self.list_action(button, window, cx);
    }
}
