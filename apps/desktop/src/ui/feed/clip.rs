use super::{Desktop, MediaTargets, signal};
use futures::{
    FutureExt,
    future::{self, Either},
};
use gpui::{Context, Window};
use iris_app::{
    Action, Command, LoadId, Phase, Player,
    feed::{Locator, View},
    resources::{ReadHandle, ReadPurpose, ReadSource, ResourceId},
};
use iris_base::rt::CancelToken;
use iris_media::{Playback, VideoOutput};
use std::{
    io::Write,
    time::{Duration, Instant},
};
use tempfile::{Builder, TempPath};

pub(super) struct Trip {
    pub owner: CancelToken,
    lane: usize,
    selected: Locator,
    origin: View,
    pause: Option<Command>,
    player: Player,
    media: Option<(Playback, TempPath)>,
}

impl Trip {
    pub fn occurrence(&self) -> u64 {
        self.selected.occurrence
    }
    pub fn matches(&self, lane: usize, selected: Option<Locator>) -> bool {
        lane == self.lane
            && selected.is_some_and(|s| {
                s.occurrence == self.selected.occurrence && s.attachment == self.selected.attachment
            })
    }
    pub fn id(&self) -> Option<LoadId> {
        self.media.as_ref().map(|(m, _)| m.id())
    }
    pub fn label(&self, appearance: crate::ui::kit::Appearance) -> String {
        let time = self.player.state().position.as_secs();
        let label = match self.player.phase() {
            Phase::Playing => appearance.label("暂停附件", "Pause audio"),
            Phase::Paused => appearance.label("继续附件", "Resume audio"),
            Phase::Ended => return appearance.label("重播附件", "Replay audio").into(),
            _ => return appearance.label("正在准备附件…", "Preparing audio…").into(),
        };
        let name = if self.selected.attachment.object.is_multiple_of(2) {
            "A"
        } else {
            "B"
        };
        format!(
            "{label} #{} {name} · {time} {}",
            self.occurrence(),
            appearance.label("秒", "s")
        )
    }
}

pub(super) fn pulse_reader(
    item: ResourceId,
    purpose: ReadPurpose,
    owner: &CancelToken,
) -> Option<ReadHandle> {
    if owner.is_cancelled() {
        return None;
    }
    let bytes = signal::wave(item.object);
    let size = bytes.len();
    let source = ReadSource::from_bytes(item, bytes.into()).no_store();
    source.revoke_with(owner).ok()?;
    source
        .grant(
            purpose,
            0..size as u64,
            Instant::now() + Duration::from_secs(30),
        )
        .ok()
}

fn prepare(item: ResourceId, owner: &CancelToken) -> Option<TempPath> {
    let reader = pulse_reader(item, ReadPurpose::Open, owner)?;
    let size = usize::try_from(reader.size()).ok()?;
    let mut file = Builder::new()
        .prefix("iris-pulse-")
        .suffix(".wav")
        .tempfile()
        .ok()?;
    file.write_all(&reader.read_at(0, size).ok()?).ok()?;
    reader.check().ok()?;
    Some(file.into_temp_path())
}

impl Desktop {
    fn current_clip(&self, owner: &CancelToken) -> bool {
        self.feed_live()
            && !owner.is_cancelled()
            && self.feed.as_ref().is_some_and(|p| {
                p.trip.as_ref().is_some_and(|trip| {
                    trip.owner.same_token(owner) && p.reading.source.resolve(trip.selected).is_ok()
                })
            })
    }

    pub(super) fn begin_clip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = &self.profile else { return };
        let session = client.session_id();
        let expected = cx.global::<MediaTargets>().selection();
        let Some(panel) = &mut self.feed else { return };
        if panel.trip.is_some() {
            return;
        }
        panel.capture();
        let lane = panel.reading.active;
        let origin = panel.reading.views[lane].return_point();
        let Some(selected) = origin.locator(&panel.reading.source) else {
            return;
        };
        let Ok(owner) = panel.owner.child() else {
            return;
        };
        panel.trip = Some(Trip {
            owner: owner.clone(),
            lane,
            selected,
            origin,
            pause: None,
            player: Player::default(),
            media: None,
        });
        window.focus(&panel.focus[lane], cx);
        let task = owner.clone();
        let prepare = cx
            .background_executor()
            .spawn(async move { prepare(selected.attachment, &task) });
        cx.spawn(async move |host, cx| {
            let file = prepare.await;
            let live = host
                .read_with(cx, |view, _| view.current_clip(&owner))
                .unwrap_or(false);
            if !live || file.is_none() {
                let _ = host.update(cx, |view, cx| view.clip_error(&owner, cx));
                return;
            }
            let hold = cx.update(|cx| MediaTargets::pause(cx, session, expected));
            let ready = match hold {
                Ok(None) => true,
                Err(()) => false,
                Ok(Some((command, ack))) => {
                    let stored = host
                        .update(cx, |view, _| {
                            let trip = view.feed.as_mut()?.trip.as_mut()?;
                            if !trip.owner.same_token(&owner) {
                                return None;
                            }
                            trip.pause = Some(command);
                            Some(())
                        })
                        .ok()
                        .flatten()
                        .is_some();
                    if !stored {
                        cx.update(|cx| MediaTargets::release(cx, command));
                        return;
                    }
                    let timeout = cx.background_executor().timer(Duration::from_secs(4));
                    matches!(
                        future::select(ack, timeout).await,
                        Either::Left((Ok(true), _))
                    )
                }
            };
            let _ = host.update(cx, |view, cx| {
                if !ready
                    || cx.global::<MediaTargets>().selection() != expected
                    || !view.current_clip(&owner)
                    || file.is_none_or(|file| !view.start_clip(file, cx))
                {
                    view.clip_error(&owner, cx);
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn start_clip(&mut self, file: TempPath, cx: &mut Context<Self>) -> bool {
        let Some(trip) = self.feed.as_mut().and_then(|p| p.trip.as_mut()) else {
            return false;
        };
        if trip
            .pause
            .is_some_and(|c| !cx.global::<MediaTargets>().held(c))
        {
            return false;
        }
        let Some(request) = trip.player.open(file.to_path_buf()) else {
            return false;
        };
        let id = request.id();
        let (notify, wake) = async_channel::bounded(1);
        let state = self.player.state();
        let mut levels = request.levels();
        levels.volume = state.volume.min(100);
        levels.muted = state.muted;
        let Ok(media) = Playback::start_with_output(
            id,
            request.path().to_owned(),
            levels,
            iris_media::PlaybackOptions {
                video: VideoOutput::Software,
                audio: self.route,
                input: Default::default(),
            },
            move || {
                let _ = notify.try_send(());
            },
        ) else {
            return false;
        };
        trip.media = Some((media, file));
        self.claim_transport(id, true, cx);
        cx.spawn(async move |host, cx| {
            while wake.recv().await.is_ok() {
                if host
                    .update(cx, |view, cx| view.receive_clip(id, cx))
                    .is_err()
                {
                    return;
                }
            }
            let _ = host.update(cx, |view, cx| {
                if let Some(trip) = view.feed.as_ref().and_then(|p| p.trip.as_ref())
                    && trip.id() == Some(id)
                {
                    let owner = trip.owner.clone();
                    view.clip_error(&owner, cx);
                }
            });
        })
        .detach();
        cx.notify();
        true
    }

    fn receive_clip(&mut self, id: LoadId, cx: &mut Context<Self>) {
        if !self.feed_live() {
            self.stop_clip(false, cx);
            return;
        }
        let Some(p) = &mut self.feed else { return };
        let Some(t) = p.trip.as_mut().filter(|t| t.id() == Some(id)) else {
            return;
        };
        let Some(result) = t.media.as_ref().and_then(|(m, _)| m.take()) else {
            return;
        };
        let Ok(update) = result else {
            let owner = t.owner.clone();
            return self.clip_error(&owner, cx);
        };
        if update.id != id || !t.player.observe(id, update.state) {
            return;
        }
        for &receipt in &update.receipts {
            t.player.settle(receipt);
            if matches!(receipt, iris_app::Receipt::Rejected(_)) {
                p.status = Some(self.appearance.label(
                    "附件操作未获确认，请重试",
                    "Audio command failed. Try again.",
                ));
            }
        }
        let phase = t.player.phase();
        self.clip_observed(id, phase, &update.receipts, cx);
        cx.notify();
    }

    pub(super) fn toggle_feed_clip(&mut self, id: LoadId, cx: &mut Context<Self>) {
        if !self.feed_live() {
            return;
        }
        let Some(p) = &mut self.feed else { return };
        let Some(t) = p.trip.as_mut().filter(|t| t.id() == Some(id)) else {
            return;
        };
        let Some((media, _)) = &t.media else { return };
        if let Some(command) = t.player.command(Action::Toggle)
            && media.send(command).is_ok()
        {
            // A manual pause takes ownership. Returning must leave the
            // background player paused even after a later attachment replay.
            if let Some(original) = t.pause.take() {
                cx.global_mut::<MediaTargets>().abandon(original);
                p.status = Some(self.appearance.label("已手动控制附件，返回后原播放将保持暂停", "You took control of the sample. The previous player will stay paused on return."));
            }
            self.transport_submitted(command, cx);
        } else {
            p.status = Some(self.appearance.label(
                "附件暂不可操作",
                "Audio controls are temporarily unavailable",
            ));
        }
        cx.notify();
    }

    fn clip_error(&mut self, owner: &CancelToken, cx: &mut Context<Self>) {
        if let Some(panel) = &mut self.feed
            && panel
                .trip
                .as_ref()
                .is_some_and(|t| t.owner.same_token(owner))
        {
            panel.status = Some(self.appearance.label(
                "未能播放附件，原队列和阅读位置已保留",
                "Unable to play audio. The previous queue and reading position are unchanged.",
            ));
            self.stop_clip(self.feed_live(), cx);
        }
    }

    pub(super) fn return_clip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.feed_live() {
            self.stop_clip(false, cx);
            return;
        }
        let Some(p) = &mut self.feed else { return };
        let Some(t) = &p.trip else { return };
        let lane = t.lane;
        p.reading.active = lane;
        if lane == 1 {
            p.reading.split = true;
        }
        if let Ok(index) = p.reading.views[lane].back(&p.reading.source, t.selected, &t.origin) {
            p.scroll(lane);
            // After a large reorder, the old top and selected row may
            // be far apart. The explicit return follows the selected row.
            if p.reading.views[lane]
                .top(&p.reading.source)
                .is_some_and(|(top, _)| {
                    top > index
                        || (top < index
                            && p.lists[lane].item_is_below_viewport(index) != Some(false))
                })
            {
                p.reveal(lane, index);
            }
        } else {
            p.status = Some(self.appearance.label(
                "原条目已移除，保留当前阅读位置",
                "The original row was removed. Kept the current position.",
            ));
        }
        window.focus(&p.focus[lane], cx);
        self.stop_clip(true, cx);
        self.sync_feed_previews(window, cx);
    }

    pub(super) fn stop_clip(&mut self, resume: bool, cx: &mut Context<Self>) {
        let Some(mut trip) = self.feed.as_mut().and_then(|p| p.trip.take()) else {
            return;
        };
        trip.owner.cancel();
        trip.player.close();
        if !resume && let Some(command) = trip.pause.take() {
            cx.global_mut::<MediaTargets>().abandon(command);
        }
        let pause = trip.pause;
        if let Some((media, file)) = trip.media.take() {
            self.transport_retired(media.id(), cx);
            media.cancel();
            let before = self.retiring.take();
            let stopped = cx.background_executor().spawn(async move {
                let result = media.shutdown();
                drop(file);
                result
            });
            self.retiring = Some(
                cx.spawn(async move |_, cx| {
                    let result = stopped.await;
                    if let Some(command) = pause {
                        cx.update(|cx| MediaTargets::release(cx, command));
                    }
                    if let Some(previous) = before {
                        previous.await?;
                    }
                    result
                })
                .shared(),
            );
        } else if let Some(command) = pause {
            gpui::App::defer(cx, move |cx| MediaTargets::release(cx, command));
        }
        cx.notify();
    }
}
