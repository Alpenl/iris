//! On-demand Normal-mode plugin playback runtime and service call bridge.
//! Zero Wasm/JS engine or epoch thread exists while disabled or scanning;
//! runtimes activate only after an explicit user command + grant.
#[cfg(all(test, feature = "devtools"))]
#[path = "playback/fixture.rs"]
mod fixture;
#[cfg(all(test, feature = "devtools"))]
#[path = "playback/tests.rs"]
mod tests;

#[cfg(all(test, feature = "devtools"))]
pub(in crate::ui::plugins) use fixture::eligible;
#[cfg(all(test, feature = "devtools"))]
use fixture::{Desk, matches_declaration};
use iris_app::{LoadId, Phase, Player, State};
#[cfg(all(test, feature = "devtools"))]
use iris_base::rt::{ThreadRole, spawn_thread};
#[cfg(test)]
use iris_plugin_host::{
    Capability,
    grants::{Access, Requester},
    highlights::HostCommand,
    runtime::{ChunkMode, Chunks, Invocation, MESSAGE_LIMIT, PlaybackSnapshot},
};
#[cfg(all(test, feature = "devtools"))]
use iris_plugin_host::{
    catalog::LocalTrust,
    install::{InstalledPackage, SelectedRelease},
    wasm::Executor,
};
use iris_plugin_host::{
    grants::Scope,
    highlights::{ErrorCode, Generation, HostEvent, Id},
    manifest::{ManifestIndex, Registration},
    runtime::{QueueOrder, Runtime, Subscription},
};
use std::collections::BTreeMap;
#[cfg(all(test, feature = "devtools"))]
use std::{
    sync::mpsc::{RecvTimeoutError, SyncSender, sync_channel},
    thread::JoinHandle,
    time::Duration,
};
#[cfg(test)]
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

/// Single-layer recursion guard shared by active control dispatches.
#[cfg(test)]
struct DispatchGuard(Arc<AtomicBool>);

#[cfg(test)]
impl DispatchGuard {
    fn enter(flag: &Arc<AtomicBool>) -> Result<Self, ErrorCode> {
        if flag.swap(true, Ordering::AcqRel) {
            return Err(ErrorCode::Denied);
        }
        Ok(Self(Arc::clone(flag)))
    }
}

#[cfg(test)]
impl Drop for DispatchGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn current(player: &Player, load: LoadId) -> Result<State, ErrorCode> {
    if !player.is_current(load)
        || !matches!(
            player.phase(),
            Phase::Playing | Phase::Paused | Phase::Ended
        )
    {
        return Err(ErrorCode::StaleHandle);
    }
    let state = player.state();
    if state.still_image || state.duration.is_none_or(|duration| duration.is_zero()) {
        return Err(ErrorCode::Unsupported);
    }
    Ok(state)
}

struct ActiveRuntime {
    owner: Registration,
    scope: Scope,
    load: LoadId,
    generation: Generation,
    runtime: Runtime,
    subscription: Option<Subscription>,
    initial: bool,
    last_paused: Option<bool>,
}

impl ActiveRuntime {
    fn stop(&mut self) {
        if let Some(sub) = self.subscription.take() {
            sub.cancel();
        }
        self.runtime.disable();
    }
}

impl Drop for ActiveRuntime {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Lazily held on `PluginCenter` in Normal profiles. Starts empty (`None` on
/// `PluginCenter`) so package scans and disabled plugins allocate zero runtime
/// state or threads.
#[derive(Default)]
pub(super) struct PlaybackBridge {
    runtimes: BTreeMap<String, ActiveRuntime>,
    #[cfg(test)]
    dispatching: Arc<AtomicBool>,
    executor_started: bool,
}

impl PlaybackBridge {
    pub(super) fn is_empty(&self) -> bool {
        self.runtimes.is_empty()
    }

    #[cfg(test)]
    pub(super) fn has_executor(&self) -> bool {
        self.executor_started
    }

    /// Observe live host playback updates for any actively subscribed Normal-mode
    /// plugins. High-frequency `Tick`/`StateChanged` coalesce in `Runtime` while
    /// discrete `Seeked`, `MediaEnded`, `MediaClosed`, and `QueueChanged` events
    /// are preserved in order. Faulting/revoked owners are retired cleanly
    /// without affecting the native `Player` or sibling plugins.
    pub(super) fn observe_player(
        &mut self,
        index: &ManifestIndex,
        player: &Player,
        load: LoadId,
        seeked: bool,
        queue: Option<(u32, Option<u32>, QueueOrder)>,
    ) {
        let mut stale = Vec::new();
        for (key, active) in &mut self.runtimes {
            if active.load != load {
                continue;
            }
            let Some(subscription) = active.subscription.clone() else {
                continue;
            };
            let Ok(state) = current(player, load) else {
                let close = HostEvent::MediaClosed {
                    generation: active.generation,
                };
                let _ = active
                    .runtime
                    .publish_to(index, active.scope, &subscription, &close);
                stale.push(key.clone());
                continue;
            };
            if seeked {
                active.generation.seek = Id(active.generation.seek.0.saturating_add(1));
                let event = HostEvent::Seeked {
                    generation: active.generation,
                    position: state.position.as_secs_f64(),
                };
                if matches!(
                    active
                        .runtime
                        .publish_to(index, active.scope, &subscription, &event),
                    Err(ErrorCode::StaleHandle | ErrorCode::Cancelled | ErrorCode::Timeout)
                ) {
                    stale.push(key.clone());
                    continue;
                }
            }
            if let Some((len, current_index, order)) = queue {
                let event = HostEvent::QueueChanged {
                    len,
                    current_index,
                    order,
                };
                if matches!(
                    active
                        .runtime
                        .publish_to(index, active.scope, &subscription, &event),
                    Err(ErrorCode::StaleHandle | ErrorCode::Cancelled | ErrorCode::Timeout)
                ) {
                    stale.push(key.clone());
                    continue;
                }
            }
            let duration = state.duration.map_or(0.0, |d| d.as_secs_f64());
            let position = state.position.as_secs_f64();
            let event = if state.ended {
                HostEvent::MediaEnded {
                    generation: active.generation,
                }
            } else if active.initial || active.last_paused != Some(state.paused) {
                let mut event = HostEvent::StateChanged {
                    generation: active.generation,
                    snapshot: Default::default(),
                };
                if let HostEvent::StateChanged { snapshot, .. } = &mut event {
                    snapshot.media = Some(active.generation.media);
                    snapshot.paused = state.paused;
                    snapshot.position = position;
                    snapshot.duration = duration;
                }
                event
            } else {
                HostEvent::Tick {
                    generation: active.generation,
                    position,
                    duration,
                    paused: state.paused,
                }
            };
            match active
                .runtime
                .publish_to(index, active.scope, &subscription, &event)
            {
                Ok(()) => {
                    active.initial = false;
                    active.last_paused = Some(state.paused);
                }
                Err(ErrorCode::Backpressure | ErrorCode::Denied) => {}
                Err(_) => stale.push(key.clone()),
            }
        }
        for key in stale {
            if let Some(mut retired) = self.runtimes.remove(&key) {
                retired.stop();
            }
        }
    }

    pub(super) fn stop_owner(&mut self, owner: &Registration) {
        let key = owner.id().to_ascii_lowercase();
        if let Some(mut active) = self.runtimes.remove(&key)
            && active.owner == *owner
        {
            active.stop();
        }
        if self.runtimes.is_empty() {
            self.executor_started = false;
        }
    }

    #[cfg(test)]
    pub(super) fn start_subscription(
        &mut self,
        index: &ManifestIndex,
        req: SubscriptionStart<'_>,
        transport: impl FnOnce(&mut Invocation, HostEvent<()>) -> Result<Vec<u8>, ErrorCode>,
    ) -> Result<Subscription, ErrorCode> {
        let _guard = DispatchGuard::enter(&self.dispatching)?;
        let SubscriptionStart {
            owner,
            command_id,
            scope,
            load,
            generation,
            deadline,
        } = req;
        let access = Access::local(
            Capability::ReadState,
            Requester::User,
            generation.media.0,
            generation.context.0,
        );
        let mut runtime = Runtime::enabled(owner.clone(), scope);
        let binding = runtime.grant(index, Requester::User, access, deadline)?;
        let job = runtime.command(index, command_id, &binding, scope, access, deadline)?;
        let done = job.exchange(transport);
        runtime.finish(index, done, scope, access, |_| ())?;
        let subscription =
            runtime.subscribe(index, scope, &binding, access, generation, deadline)?;
        let key = owner.id().to_ascii_lowercase();
        if let Some(mut previous) = self.runtimes.remove(&key) {
            previous.stop();
        }
        self.runtimes.insert(
            key,
            ActiveRuntime {
                owner,
                scope,
                load,
                generation,
                runtime,
                subscription: Some(subscription.clone()),
                initial: true,
                last_paused: None,
            },
        );
        Ok(subscription)
    }

    #[cfg(test)]
    pub(super) fn next_event(
        &mut self,
        index: &ManifestIndex,
        owner: &Registration,
        subscription: &Subscription,
    ) -> Result<Option<HostEvent<()>>, ErrorCode> {
        let key = owner.id().to_ascii_lowercase();
        let active = self
            .runtimes
            .get_mut(&key)
            .filter(|a| a.owner == *owner)
            .ok_or(ErrorCode::StaleHandle)?;
        active.runtime.next_event(index, active.scope, subscription)
    }

    #[cfg(test)]
    pub(super) fn snapshot(
        &mut self,
        index: &ManifestIndex,
        owner: &Registration,
        subscription: &Subscription,
    ) -> Result<Option<PlaybackSnapshot>, ErrorCode> {
        let key = owner.id().to_ascii_lowercase();
        let active = self
            .runtimes
            .get_mut(&key)
            .filter(|a| a.owner == *owner)
            .ok_or(ErrorCode::StaleHandle)?;
        active.runtime.snapshot(index, active.scope, subscription)
    }

    /// Execute one bounded non-media control invocation with single-layer
    /// recursion rejection and per-owner fault isolation.
    #[cfg(test)]
    pub(super) fn invoke_control<T>(
        &mut self,
        index: &ManifestIndex,
        req: ControlRequest<'_>,
        transport: impl FnOnce(&mut Invocation, HostEvent<()>) -> Result<Vec<u8>, ErrorCode>,
        apply: impl FnOnce(&[HostCommand]) -> T,
    ) -> Result<T, ErrorCode> {
        let _guard = DispatchGuard::enter(&self.dispatching)?;
        let ControlRequest {
            owner,
            command_id,
            scope,
            access,
            deadline,
        } = req;
        let key = owner.id().to_ascii_lowercase();
        let active = self
            .runtimes
            .get_mut(&key)
            .filter(|a| a.owner == *owner && a.scope == scope)
            .ok_or(ErrorCode::StaleHandle)?;
        let binding = active
            .runtime
            .grant(index, Requester::User, access, deadline)?;
        let job = active
            .runtime
            .command(index, command_id, &binding, scope, access, deadline)?;
        let done = job.exchange(transport);
        let result = active.runtime.finish(index, done, scope, access, apply);
        if matches!(
            result,
            Err(ErrorCode::Timeout
                | ErrorCode::IoError
                | ErrorCode::Internal
                | ErrorCode::QuotaExceeded)
        ) && let Some(mut faulted) = self.runtimes.remove(&key)
        {
            faulted.stop();
        }
        result
    }

    /// Run a slow-export chunk stream (`ChunkMode::Export`) without dropping
    /// chunks under consumer backpressure.
    #[cfg(test)]
    pub(super) fn run_export_chunks(
        &mut self,
        index: &ManifestIndex,
        req: ControlRequest<'_>,
        stream: impl FnOnce(&mut Chunks<'_>) -> Result<Vec<u8>, ErrorCode>,
    ) -> Result<(), ErrorCode> {
        let _guard = DispatchGuard::enter(&self.dispatching)?;
        let ControlRequest {
            owner,
            command_id,
            scope,
            access,
            deadline,
        } = req;
        let key = owner.id().to_ascii_lowercase();
        let active = self
            .runtimes
            .get_mut(&key)
            .filter(|a| a.owner == *owner && a.scope == scope)
            .ok_or(ErrorCode::StaleHandle)?;
        let binding = active
            .runtime
            .grant(index, Requester::User, access, deadline)?;
        let job = active
            .runtime
            .command(index, command_id, &binding, scope, access, deadline)?;
        let done = job.exchange(|invocation, _| {
            let mut chunks = invocation.chunks(ChunkMode::Export)?;
            stream(&mut chunks)
        });
        active.runtime.finish(index, done, scope, access, |_| ())
    }
}

#[cfg(test)]
pub(super) struct SubscriptionStart<'a> {
    pub owner: Registration,
    pub command_id: &'a str,
    pub scope: Scope,
    pub load: LoadId,
    pub generation: Generation,
    pub deadline: Instant,
}

#[cfg(test)]
pub(super) struct ControlRequest<'a> {
    pub owner: &'a Registration,
    pub command_id: &'a str,
    pub scope: Scope,
    pub access: Access,
    pub deadline: Instant,
}

// --- Devtools-only signed fixture playback exercise ---

#[cfg(all(test, feature = "devtools"))]
const FIRST: Generation = Generation {
    media: Id(1),
    context: Id(1),
    seek: Id(0),
};

#[cfg(all(test, feature = "devtools"))]
struct Review {
    profile: (u64, u64),
    owner: Registration,
    selection: SelectedRelease,
    window: u64,
    load: LoadId,
}

#[cfg(all(test, feature = "devtools"))]
enum Decision {
    Decline,
    ReadCurrentPlayback,
}

#[cfg(all(test, feature = "devtools"))]
impl Review {
    fn request(desk: &Desk, window: u64, player: &Player, load: LoadId) -> Result<Self, ErrorCode> {
        current(player, load)?;
        if window == 0
            || desk
                .center
                .inspect(|index, _| index.get(&desk.owner).is_some_and(matches_declaration))
                != Some(true)
        {
            return Err(ErrorCode::Denied);
        }
        let (_, selection, _) = desk
            .center
            .installation(desk.profile, &desk.owner)
            .ok_or(ErrorCode::StaleHandle)?;
        Ok(Self {
            profile: desk.profile,
            owner: desk.owner.clone(),
            selection,
            window,
            load,
        })
    }

    fn scope(&self) -> Scope {
        Scope::normal(self.profile.0, self.window, FIRST.context.0, FIRST.media.0)
    }

    fn package(&self, desk: &Desk) -> Result<(InstalledPackage, LocalTrust), ErrorCode> {
        if self.profile != desk.profile || self.owner != desk.owner {
            return Err(ErrorCode::StaleHandle);
        }
        let (store, selected, trust) = desk
            .center
            .installation(self.profile, &self.owner)
            .ok_or(ErrorCode::StaleHandle)?;
        if !self.selection.same_selection(&selected) {
            return Err(ErrorCode::StaleHandle);
        }
        let package = store
            .current(self.owner.id(), &trust)
            .map_err(|_| ErrorCode::Denied)?
            .filter(|p| p.matches_selection(&self.selection))
            .ok_or(ErrorCode::StaleHandle)?;
        Ok((package, trust))
    }

    fn decide(
        self,
        desk: &Desk,
        window: u64,
        player: &Player,
        decision: Decision,
    ) -> Result<Observer, ErrorCode> {
        if matches!(decision, Decision::Decline) {
            return Err(ErrorCode::Denied);
        }
        if self.window != window {
            return Err(ErrorCode::StaleHandle);
        }
        current(player, self.load)?;
        let (package, trust) = self.package(desk)?;
        let scope = self.scope();
        let access = Access::local(
            Capability::ReadState,
            Requester::User,
            FIRST.media.0,
            FIRST.context.0,
        );
        let expires = Instant::now() + Duration::from_secs(30);
        let mut runtime = Runtime::enabled(self.owner.clone(), scope);
        let (binding, job) = desk
            .center
            .inspect(|index, _| {
                let binding = runtime.grant(index, Requester::User, access, expires)?;
                let job = runtime.command(index, "observe", &binding, scope, access, expires)?;
                Ok::<_, ErrorCode>((binding, job))
            })
            .ok_or(ErrorCode::Denied)??;
        let mut executor = Executor::new()?;
        let clock = Clock::start(&executor)?;
        let done = executor.execute(&package, &trust, job);
        self.package(desk)?;
        let subscription = desk
            .center
            .inspect(|index, _| {
                runtime.finish(index, done, scope, access, |commands| {
                    assert!(commands.is_empty());
                })?;
                runtime.subscribe(index, scope, &binding, access, FIRST, expires)
            })
            .ok_or(ErrorCode::Denied)??;
        Ok(Observer {
            request: self,
            runtime,
            executor,
            subscription,
            clock: Some(clock),
            initial: true,
        })
    }
}

#[cfg(all(test, feature = "devtools"))]
struct Observer {
    request: Review,
    runtime: Runtime,
    executor: Executor,
    subscription: Subscription,
    clock: Option<Clock>,
    initial: bool,
}

#[cfg(all(test, feature = "devtools"))]
impl Observer {
    fn observe(&mut self, desk: &Desk, window: u64, player: &Player) -> Result<(), ErrorCode> {
        if self.request.window != window {
            return Err(ErrorCode::StaleHandle);
        }
        let state = current(player, self.request.load).inspect_err(|_| self.stop())?;
        let generation = FIRST;
        let position = state.position.as_secs_f64();
        let duration = state.duration.ok_or(ErrorCode::Unsupported)?.as_secs_f64();
        let event = if state.ended {
            HostEvent::MediaEnded { generation }
        } else if self.initial {
            let mut event = HostEvent::StateChanged {
                generation,
                snapshot: Default::default(),
            };
            if let HostEvent::StateChanged { snapshot, .. } = &mut event {
                snapshot.media = Some(generation.media);
                snapshot.paused = state.paused;
                snapshot.position = position;
                snapshot.duration = duration;
            }
            event
        } else {
            HostEvent::Tick {
                generation,
                position,
                duration,
                paused: state.paused,
            }
        };
        self.deliver(desk, event)?;
        self.initial = false;
        Ok(())
    }

    fn deliver(&mut self, desk: &Desk, event: HostEvent<()>) -> Result<(), ErrorCode> {
        let result = (|| {
            self.subscription.check()?;
            let (package, trust) = self.request.package(desk)?;
            let scope = self.request.scope();
            let delivered = desk
                .center
                .inspect(|index, _| {
                    self.runtime
                        .publish_to(index, scope, &self.subscription, &event)?;
                    self.executor.deliver_playback(
                        &package,
                        &trust,
                        &mut self.runtime,
                        index,
                        scope,
                        &self.subscription,
                    )
                })
                .ok_or(ErrorCode::Denied)??;
            self.request.package(desk)?;
            delivered.then_some(()).ok_or(ErrorCode::BadState)
        })();
        if result.is_err() {
            self.stop();
        }
        result
    }

    fn close(&mut self, desk: &Desk, player: &mut Player) -> Result<(), ErrorCode> {
        current(player, self.request.load).inspect_err(|_| self.stop())?;
        let result = self.deliver(desk, HostEvent::MediaClosed { generation: FIRST });
        self.stop();
        player.close();
        result
    }

    fn stop(&mut self) {
        self.subscription.cancel();
        self.runtime.revoke(Capability::ReadState);
        self.executor.shutdown();
        self.clock = None;
    }
}

#[cfg(all(test, feature = "devtools"))]
struct Clock {
    stop: SyncSender<()>,
    timer: Option<JoinHandle<()>>,
}

#[cfg(all(test, feature = "devtools"))]
impl Clock {
    fn start(executor: &Executor) -> Result<Self, ErrorCode> {
        let (stop, stopped) = sync_channel(1);
        let clock = executor.ticker();
        let timer = spawn_thread(ThreadRole::WasmEpochTimer, move || {
            while matches!(
                stopped.recv_timeout(Duration::from_millis(10)),
                Err(RecvTimeoutError::Timeout)
            ) {
                clock.tick();
            }
        })
        .map_err(|_| ErrorCode::Internal)?;
        Ok(Self {
            stop,
            timer: Some(timer),
        })
    }
}

#[cfg(all(test, feature = "devtools"))]
impl Drop for Clock {
    fn drop(&mut self) {
        let _ = self.stop.try_send(());
        if let Some(timer) = self.timer.take() {
            let _ = timer.join();
        }
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;
    use crate::ui::plugins::{PluginCenter, catalog};
    use iris_plugin_host::ProfileMode;
    use std::time::Duration;

    fn manifest_bytes(id: &str) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "id": id,
            "name": "Ordinary playback observer",
            "version": "0.0.1",
            "api_version": "0.0.9",
            "protocol": 2,
            "abi": 2,
            "entry": "plugin.wasm",
            "commands": [
                {"id": "observe", "title": "Observe playback"},
                {"id": "enhance", "title": "Export enhance"},
                {"id": "notify", "title": "Notify"}
            ],
            "subscribe_events": ["seeked", "media_ended", "media_closed", "queue_changed"],
            "permissions": ["read_state", "media_enhance", "notifications"]
        }))
        .unwrap()
    }

    fn ok_empty() -> Vec<u8> {
        br#"{"ok":[]}"#.to_vec()
    }

    fn open_player() -> (Player, LoadId) {
        let mut player = Player::default();
        let load = player.open("private-local-media.mkv".into()).unwrap().id();
        assert!(player.observe(
            load,
            State {
                duration: Some(Duration::from_secs(120)),
                position: Duration::from_secs(10),
                paused: false,
                ..State::default()
            }
        ));
        (player, load)
    }

    #[test]
    fn lazy_playback_runtime_stays_unallocated_when_disabled_and_across_100_package_scan() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let entries: Vec<_> = (0..100)
            .map(|i| {
                serde_json::json!({
                    "id": format!("community.pkg-{i:03}"),
                    "name": format!("Package {i}"),
                    "summary": format!("Summary for package {i}"),
                    "kind": "tool",
                    "github_spec": format!("iris-plugins/pkg-{i:03}"),
                    "author": "Test",
                    "tags": ["tool"],
                    "homepage": format!("https://github.com/iris-plugins/pkg-{i:03}"),
                    "min_iris_version": "0.0.63",
                    "api_version": "0.0.9",
                    "permissions_hint": ["read_state"]
                })
            })
            .collect();
        let registry = root.join("registry.json");
        std::fs::write(
            &registry,
            serde_json::to_vec(&serde_json::json!({
                "schema_version": 2,
                "updated_at": "2026-12-30",
                "entries": entries
            }))
            .unwrap(),
        )
        .unwrap();
        let listed = catalog::discover(&registry, ProfileMode::Normal).unwrap();
        assert_eq!(listed.len(), 100);

        let mut center = PluginCenter::for_profile(ProfileMode::Normal);
        assert!(!center.has_active_playback());
        assert!(!center.has_playback_executor());
        // Safe / Private profiles never allow playback bridge activation.
        let mut private = PluginCenter::for_profile(ProfileMode::Private);
        assert_eq!(private.playback_mut().err(), Some(ErrorCode::Denied));
        let mut safe = PluginCenter::for_profile(ProfileMode::Safe);
        assert_eq!(safe.playback_mut().err(), Some(ErrorCode::Denied));
        // Even registering 100 manifests without explicit user enable/grant
        // keeps playback bridge completely unallocated.
        center
            .edit(|index, _| {
                for i in 0..100 {
                    index
                        .register(&manifest_bytes(&format!("community.pkg-{i:03}")))
                        .unwrap();
                }
            })
            .unwrap();
        assert!(!center.has_active_playback());
        assert!(!center.has_playback_executor());
    }

    #[test]
    fn coalesces_ticks_preserves_discrete_events_and_strips_private_snapshot_fields() {
        let mut index = ManifestIndex::default();
        let owner = index.register(&manifest_bytes("sample.observer")).unwrap();
        let (mut player, load) = open_player();
        let scope = Scope::normal(7, 1, 1, 1);
        let generation = Generation {
            media: Id(1),
            context: Id(1),
            seek: Id(0),
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut bridge = PlaybackBridge::default();
        let sub = bridge
            .start_subscription(
                &index,
                SubscriptionStart {
                    owner: owner.clone(),
                    command_id: "observe",
                    scope,
                    load,
                    generation,
                    deadline,
                },
                |_, _| Ok(ok_empty()),
            )
            .unwrap();
        assert!(!bridge.has_executor());

        // Initial StateChanged + burst of Ticks coalesce down to latest Tick
        bridge.observe_player(&index, &player, load, false, None);
        for sec in 11..=15 {
            assert!(player.observe(
                load,
                State {
                    duration: Some(Duration::from_secs(120)),
                    position: Duration::from_secs(sec),
                    paused: false,
                    ..State::default()
                }
            ));
            bridge.observe_player(&index, &player, load, false, None);
        }
        // Discrete Seeked + QueueChanged + MediaEnded + MediaClosed must all survive
        assert!(player.observe(
            load,
            State {
                duration: Some(Duration::from_secs(120)),
                position: Duration::from_secs(42),
                paused: false,
                ..State::default()
            }
        ));
        bridge.observe_player(
            &index,
            &player,
            load,
            true,
            Some((5, Some(2), QueueOrder::Sequential)),
        );
        assert!(player.observe(
            load,
            State {
                duration: Some(Duration::from_secs(120)),
                position: Duration::from_secs(120),
                paused: false,
                ended: true,
                ..State::default()
            }
        ));
        bridge.observe_player(&index, &player, load, false, None);

        let snap = bridge
            .snapshot(&index, &owner, &sub)
            .unwrap()
            .expect("live playback snapshot");
        assert_eq!(snap.position, 42.0);
        assert_eq!(snap.duration, 120.0);
        assert!(snap.uri.is_none() && snap.title.is_none());

        let mut received = Vec::new();
        while let Some(ev) = bridge.next_event(&index, &owner, &sub).unwrap() {
            received.push(ev);
        }
        assert!(matches!(received[0], HostEvent::StateChanged { .. }));
        assert!(matches!(
            received[1],
            HostEvent::Tick { position, .. } if position == 15.0
        ));
        assert!(matches!(
            received[2],
            HostEvent::Seeked { position, .. } if position == 42.0
        ));
        assert!(matches!(
            received[3],
            HostEvent::QueueChanged {
                len: 5,
                current_index: Some(2),
                order: QueueOrder::Sequential
            }
        ));
        assert!(matches!(received[4], HostEvent::Tick { position, .. } if position == 42.0));
        assert!(matches!(received[5], HostEvent::MediaEnded { .. }));

        // Closing player publishes MediaClosed and cleans up runtime
        player.close();
        bridge.observe_player(&index, &player, load, false, None);
        assert!(bridge.is_empty());
    }

    #[test]
    fn enforces_control_payload_bounds_rejects_recursion_and_streams_export_without_drop() {
        let mut index = ManifestIndex::default();
        let owner = index.register(&manifest_bytes("sample.exporter")).unwrap();
        let (player, load) = open_player();
        let scope = Scope::normal(7, 1, 1, 1);
        let generation = Generation {
            media: Id(1),
            context: Id(1),
            seek: Id(0),
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut bridge = PlaybackBridge::default();
        let _sub = bridge
            .start_subscription(
                &index,
                SubscriptionStart {
                    owner: owner.clone(),
                    command_id: "observe",
                    scope,
                    load,
                    generation,
                    deadline,
                },
                |_, _| Ok(ok_empty()),
            )
            .unwrap();

        // Single-layer recursion guard: entering while dispatching is Denied.
        let nested_guard = DispatchGuard::enter(&bridge.dispatching).unwrap();
        let notify = Access::local(Capability::Notifications, Requester::User, 1, 1);
        assert_eq!(
            bridge.invoke_control(
                &index,
                ControlRequest {
                    owner: &owner,
                    command_id: "notify",
                    scope,
                    access: notify,
                    deadline,
                },
                |_, _| Ok(ok_empty()),
                |_| ()
            ),
            Err(ErrorCode::Denied)
        );
        drop(nested_guard);

        // Slow-export chunk streaming preserves exact ordering under backpressure
        let enhance = Access::local(Capability::MediaEnhance, Requester::User, 1, 1);
        let mut collected = Vec::new();
        bridge
            .run_export_chunks(
                &index,
                ControlRequest {
                    owner: &owner,
                    command_id: "enhance",
                    scope,
                    access: enhance,
                    deadline,
                },
                |chunks| {
                    chunks.offer(0, b"chunk-0")?;
                    // Consumer has not drained yet -> Backpressure, chunk 0 NOT dropped
                    assert_eq!(chunks.offer(1, b"chunk-1"), Err(ErrorCode::Backpressure));
                    assert_eq!(chunks.offer(2, b"chunk-2"), Err(ErrorCode::OutOfWindow));
                    collected.push(chunks.take()?.unwrap());
                    chunks.offer(1, b"chunk-1")?;
                    collected.push(chunks.take()?.unwrap());
                    chunks.offer(2, b"chunk-2")?;
                    collected.push(chunks.take()?.unwrap());
                    Ok(ok_empty())
                },
            )
            .unwrap();
        assert_eq!(
            collected,
            vec![
                (0, b"chunk-0".to_vec()),
                (1, b"chunk-1".to_vec()),
                (2, b"chunk-2".to_vec()),
            ]
        );

        // Oversized non-media control payload (> MESSAGE_LIMIT) fails cleanly
        // and isolates the fault to that owner without harming the Player.
        let oversized = vec![b' '; MESSAGE_LIMIT + 1];
        assert_eq!(
            bridge.invoke_control(
                &index,
                ControlRequest {
                    owner: &owner,
                    command_id: "notify",
                    scope,
                    access: notify,
                    deadline,
                },
                move |_, _| Ok(oversized),
                |_| ()
            ),
            Err(ErrorCode::QuotaExceeded)
        );
        assert!(bridge.is_empty());
        assert_eq!(player.phase(), Phase::Playing);
    }

    #[test]
    fn fault_in_one_plugin_does_not_interrupt_native_player_or_sibling_plugin() {
        let mut index = ManifestIndex::default();
        let faulty = index.register(&manifest_bytes("sample.faulty")).unwrap();
        let healthy = index.register(&manifest_bytes("sample.healthy")).unwrap();
        let (mut player, load) = open_player();
        let scope = Scope::normal(7, 1, 1, 1);
        let generation = Generation {
            media: Id(1),
            context: Id(1),
            seek: Id(0),
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut bridge = PlaybackBridge::default();
        let sub_faulty = bridge
            .start_subscription(
                &index,
                SubscriptionStart {
                    owner: faulty.clone(),
                    command_id: "observe",
                    scope,
                    load,
                    generation,
                    deadline,
                },
                |_, _| Ok(ok_empty()),
            )
            .unwrap();
        let sub_healthy = bridge
            .start_subscription(
                &index,
                SubscriptionStart {
                    owner: healthy.clone(),
                    command_id: "observe",
                    scope,
                    load,
                    generation,
                    deadline,
                },
                |_, _| Ok(ok_empty()),
            )
            .unwrap();

        let notify = Access::local(Capability::Notifications, Requester::User, 1, 1);
        assert_eq!(
            bridge.invoke_control(
                &index,
                ControlRequest {
                    owner: &faulty,
                    command_id: "notify",
                    scope,
                    access: notify,
                    deadline,
                },
                |_, _| Err(ErrorCode::Timeout),
                |_| ()
            ),
            Err(ErrorCode::Timeout)
        );
        // Faulty owner is torn down; native player and healthy sibling keep running.
        assert_eq!(sub_faulty.check(), Err(ErrorCode::Cancelled));
        assert!(sub_healthy.check().is_ok());
        assert_eq!(player.phase(), Phase::Playing);
        assert!(player.observe(
            load,
            State {
                duration: Some(Duration::from_secs(120)),
                position: Duration::from_secs(25),
                paused: false,
                ..State::default()
            }
        ));
        bridge.observe_player(&index, &player, load, false, None);
        assert!(matches!(
            bridge.next_event(&index, &healthy, &sub_healthy).unwrap(),
            Some(HostEvent::StateChanged { .. })
        ));
    }
}
