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

#[cfg(test)]
struct DispatchGuard(Arc<AtomicBool>);

#[cfg(test)]
impl DispatchGuard {
    fn enter(flag: &Arc<AtomicBool>) -> Result<Self, ErrorCode> {
        (!flag.swap(true, Ordering::AcqRel))
            .then(|| Self(Arc::clone(flag)))
            .ok_or(ErrorCode::Denied)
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
    if state.still_image || state.duration.is_none_or(|d| d.is_zero()) {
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

#[derive(Default)]
pub(super) struct PlaybackBridge {
    runtimes: BTreeMap<String, ActiveRuntime>,
    #[cfg(test)]
    dispatching: Arc<AtomicBool>,
    executor_started: bool,
}

fn playback_event(
    generation: Generation,
    state: State,
    duration: f64,
    state_changed: bool,
) -> HostEvent<()> {
    let position = state.position.as_secs_f64();
    if state.ended {
        HostEvent::MediaEnded { generation }
    } else if state_changed {
        let snapshot = iris_plugin_host::runtime::PlaybackSnapshot {
            media: Some(generation.media),
            paused: state.paused,
            position,
            duration,
            ..Default::default()
        };
        HostEvent::StateChanged {
            generation,
            snapshot,
        }
    } else {
        HostEvent::Tick {
            generation,
            position,
            duration,
            paused: state.paused,
        }
    }
}

fn is_fatal_publish(err: &Result<(), ErrorCode>) -> bool {
    matches!(
        err,
        Err(ErrorCode::StaleHandle | ErrorCode::Cancelled | ErrorCode::Timeout)
    )
}

impl PlaybackBridge {
    pub(super) fn is_empty(&self) -> bool {
        self.runtimes.is_empty()
    }

    #[cfg(test)]
    pub(super) fn has_executor(&self) -> bool {
        self.executor_started
    }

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
            let Some(sub) = active.subscription.clone() else {
                continue;
            };
            let Ok(state) = current(player, load) else {
                let close = HostEvent::MediaClosed {
                    generation: active.generation,
                };
                let _ = active.runtime.publish_to(index, active.scope, &sub, &close);
                stale.push(key.clone());
                continue;
            };
            if seeked {
                active.generation.seek = Id(active.generation.seek.0.saturating_add(1));
                let ev = HostEvent::Seeked {
                    generation: active.generation,
                    position: state.position.as_secs_f64(),
                };
                if is_fatal_publish(&active.runtime.publish_to(index, active.scope, &sub, &ev)) {
                    stale.push(key.clone());
                    continue;
                }
            }
            if let Some((len, current_index, order)) = queue {
                let ev = HostEvent::QueueChanged {
                    len,
                    current_index,
                    order,
                };
                if is_fatal_publish(&active.runtime.publish_to(index, active.scope, &sub, &ev)) {
                    stale.push(key.clone());
                    continue;
                }
            }
            let event = playback_event(
                active.generation,
                state,
                state.duration.map_or(0.0, |d| d.as_secs_f64()),
                active.initial || active.last_paused != Some(state.paused),
            );
            match active.runtime.publish_to(index, active.scope, &sub, &event) {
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
        if self.runtimes.get(&key).is_some_and(|a| a.owner == *owner)
            && let Some(mut active) = self.runtimes.remove(&key)
        {
            active.stop();
        }
        if self.runtimes.is_empty() {
            self.executor_started = false;
        }
    }

    #[cfg(test)]
    fn start_subscription(
        &mut self,
        index: &ManifestIndex,
        owner: &Registration,
        scope: Scope,
        load: LoadId,
        deadline: Instant,
    ) -> Result<Subscription, ErrorCode> {
        let _guard = DispatchGuard::enter(&self.dispatching)?;
        let generation = Generation {
            media: Id(1),
            context: Id(1),
            seek: Id(0),
        };
        let access = Access::local(Capability::ReadState, Requester::User, 1, 1);
        let mut runtime = Runtime::enabled(owner.clone(), scope);
        let binding = runtime.grant(index, Requester::User, access, deadline)?;
        let done = runtime
            .command(index, "observe", &binding, scope, access, deadline)?
            .exchange(|_, _| Ok(br#"{"ok":[]}"#.to_vec()));
        runtime.finish(index, done, scope, access, |_| ())?;
        let subscription =
            runtime.subscribe(index, scope, &binding, access, generation, deadline)?;
        let key = owner.id().to_ascii_lowercase();
        if let Some(mut prev) = self.runtimes.remove(&key) {
            prev.stop();
        }
        self.runtimes.insert(
            key,
            ActiveRuntime {
                owner: owner.clone(),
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
    fn active_mut(&mut self, owner: &Registration) -> Result<&mut ActiveRuntime, ErrorCode> {
        self.runtimes
            .get_mut(&owner.id().to_ascii_lowercase())
            .filter(|a| a.owner == *owner)
            .ok_or(ErrorCode::StaleHandle)
    }

    #[cfg(test)]
    fn next_event(
        &mut self,
        index: &ManifestIndex,
        owner: &Registration,
        sub: &Subscription,
    ) -> Result<Option<HostEvent<()>>, ErrorCode> {
        let a = self.active_mut(owner)?;
        a.runtime.next_event(index, a.scope, sub)
    }

    #[cfg(test)]
    fn snapshot(
        &mut self,
        index: &ManifestIndex,
        owner: &Registration,
        sub: &Subscription,
    ) -> Result<Option<PlaybackSnapshot>, ErrorCode> {
        let a = self.active_mut(owner)?;
        a.runtime.snapshot(index, a.scope, sub)
    }

    #[cfg(test)]
    fn run_control<T>(
        &mut self,
        index: &ManifestIndex,
        (owner, command_id, scope, cap, deadline): (
            &Registration,
            &str,
            Scope,
            Capability,
            Instant,
        ),
        retire_on_fault: bool,
        transport: impl FnOnce(&mut Invocation, HostEvent<()>) -> Result<Vec<u8>, ErrorCode>,
        apply: impl FnOnce(&[HostCommand]) -> T,
    ) -> Result<T, ErrorCode> {
        let _guard = DispatchGuard::enter(&self.dispatching)?;
        let access = Access::local(cap, Requester::User, 1, 1);
        let key = owner.id().to_ascii_lowercase();
        let active = self
            .runtimes
            .get_mut(&key)
            .filter(|a| a.owner == *owner && a.scope == scope)
            .ok_or(ErrorCode::StaleHandle)?;
        let binding = active
            .runtime
            .grant(index, Requester::User, access, deadline)?;
        let done = active
            .runtime
            .command(index, command_id, &binding, scope, access, deadline)?
            .exchange(transport);
        let result = active.runtime.finish(index, done, scope, access, apply);
        if retire_on_fault
            && matches!(
                result,
                Err(ErrorCode::Timeout
                    | ErrorCode::IoError
                    | ErrorCode::Internal
                    | ErrorCode::QuotaExceeded)
            )
            && let Some(mut faulted) = self.runtimes.remove(&key)
        {
            faulted.stop();
        }
        result
    }
}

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
                .inspect(|i, _| i.get(&desk.owner).is_some_and(matches_declaration))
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
                let b = runtime.grant(index, Requester::User, access, expires)?;
                Ok::<_, ErrorCode>((
                    b.clone(),
                    runtime.command(index, "observe", &b, scope, access, expires)?,
                ))
            })
            .ok_or(ErrorCode::Denied)??;
        let mut executor = Executor::new()?;
        let clock = Clock::start(&executor)?;
        let done = executor.execute(&package, &trust, job);
        self.package(desk)?;
        let subscription = desk
            .center
            .inspect(|index, _| {
                runtime.finish(index, done, scope, access, |cmds| assert!(cmds.is_empty()))?;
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
        let duration = state.duration.ok_or(ErrorCode::Unsupported)?.as_secs_f64();
        self.deliver(desk, playback_event(FIRST, state, duration, self.initial))?;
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
            "id": id, "name": "Ordinary playback observer", "version": "0.0.1",
            "api_version": "0.0.9", "protocol": 2, "abi": 2, "entry": "plugin.wasm",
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

    fn open_player() -> (Player, LoadId) {
        let mut player = Player::default();
        let load = player.open("private-local-media.mkv".into()).unwrap().id();
        observe_pos(&mut player, load, 10, false);
        (player, load)
    }

    fn observe_pos(player: &mut Player, load: LoadId, secs: u64, ended: bool) {
        assert!(player.observe(
            load,
            State {
                duration: Some(Duration::from_secs(120)),
                position: Duration::from_secs(secs),
                paused: false,
                ended,
                ..State::default()
            }
        ));
    }

    #[test]
    fn lazy_playback_runtime_stays_unallocated_when_disabled_and_across_100_package_scan() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let entries: Vec<_> = (0..100)
            .map(|i| {
                serde_json::json!({
                    "id": format!("community.pkg-{i:03}"), "name": format!("Package {i}"),
                    "summary": format!("Summary for package {i}"), "kind": "tool",
                    "github_spec": format!("iris-plugins/pkg-{i:03}"), "author": "Test",
                    "tags": ["tool"], "homepage": format!("https://github.com/iris-plugins/pkg-{i:03}"),
                    "min_iris_version": "0.0.63", "api_version": "0.0.9", "permissions_hint": ["read_state"]
                })
            })
            .collect();
        let registry = root.join("registry.json");
        std::fs::write(
            &registry,
            serde_json::to_vec(&serde_json::json!({ "schema_version": 2, "updated_at": "2026-12-30", "entries": entries })).unwrap(),
        )
        .unwrap();
        assert_eq!(
            catalog::discover(&registry, ProfileMode::Normal)
                .unwrap()
                .len(),
            100
        );

        let mut center = PluginCenter::for_profile(ProfileMode::Normal);
        assert!(!center.has_active_playback() && !center.has_playback_executor());
        for mode in [ProfileMode::Private, ProfileMode::Safe] {
            assert_eq!(
                PluginCenter::for_profile(mode).playback_mut().err(),
                Some(ErrorCode::Denied)
            );
        }
        center
            .edit(|index, _| {
                for i in 0..100 {
                    index
                        .register(&manifest_bytes(&format!("community.pkg-{i:03}")))
                        .unwrap();
                }
            })
            .unwrap();
        assert!(!center.has_active_playback() && !center.has_playback_executor());
    }

    fn setup_bridge(
        ids: &[&str],
    ) -> (
        ManifestIndex,
        Vec<Registration>,
        Player,
        LoadId,
        Scope,
        Instant,
        PlaybackBridge,
        Vec<Subscription>,
    ) {
        let mut index = ManifestIndex::default();
        let owners: Vec<_> = ids
            .iter()
            .map(|id| index.register(&manifest_bytes(id)).unwrap())
            .collect();
        let (player, load) = open_player();
        let (scope, deadline) = (
            Scope::normal(7, 1, 1, 1),
            Instant::now() + Duration::from_secs(30),
        );
        let mut bridge = PlaybackBridge::default();
        let subs = owners
            .iter()
            .map(|o| {
                bridge
                    .start_subscription(&index, o, scope, load, deadline)
                    .unwrap()
            })
            .collect();
        (index, owners, player, load, scope, deadline, bridge, subs)
    }

    fn run_notify(
        bridge: &mut PlaybackBridge,
        index: &ManifestIndex,
        owner: &Registration,
        scope: Scope,
        deadline: Instant,
        transport: impl FnOnce(&mut Invocation, HostEvent<()>) -> Result<Vec<u8>, ErrorCode>,
    ) -> Result<(), ErrorCode> {
        bridge.run_control(
            index,
            (owner, "notify", scope, Capability::Notifications, deadline),
            true,
            transport,
            |_| (),
        )
    }

    #[test]
    fn coalesces_ticks_preserves_discrete_events_and_strips_private_snapshot_fields() {
        let (index, owners, mut player, load, _, _, mut bridge, subs) =
            setup_bridge(&["sample.observer"]);
        let (owner, sub) = (&owners[0], &subs[0]);
        assert!(!bridge.has_executor());

        bridge.observe_player(&index, &player, load, false, None);
        for sec in 11..=15 {
            observe_pos(&mut player, load, sec, false);
            bridge.observe_player(&index, &player, load, false, None);
        }
        observe_pos(&mut player, load, 42, false);
        bridge.observe_player(
            &index,
            &player,
            load,
            true,
            Some((5, Some(2), QueueOrder::Sequential)),
        );
        observe_pos(&mut player, load, 120, true);
        bridge.observe_player(&index, &player, load, false, None);

        let snap = bridge.snapshot(&index, owner, sub).unwrap().unwrap();
        assert_eq!((snap.position, snap.duration), (42.0, 120.0));
        assert!(snap.uri.is_none() && snap.title.is_none());

        let mut received = Vec::new();
        while let Some(ev) = bridge.next_event(&index, owner, sub).unwrap() {
            received.push(ev);
        }
        assert!(matches!(received[0], HostEvent::StateChanged { .. }));
        assert!(matches!(received[1], HostEvent::Tick { position, .. } if position == 15.0));
        assert!(matches!(received[2], HostEvent::Seeked { position, .. } if position == 42.0));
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

        player.close();
        bridge.observe_player(&index, &player, load, false, None);
        assert!(bridge.is_empty());
    }

    #[test]
    fn enforces_control_payload_bounds_rejects_recursion_and_streams_export_without_drop() {
        let (index, owners, player, _, scope, deadline, mut bridge, _) =
            setup_bridge(&["sample.exporter"]);
        let owner = &owners[0];

        let nested_guard = DispatchGuard::enter(&bridge.dispatching).unwrap();
        assert_eq!(
            run_notify(&mut bridge, &index, owner, scope, deadline, |_, _| Ok(
                br#"{"ok":[]}"#.to_vec()
            )),
            Err(ErrorCode::Denied)
        );
        drop(nested_guard);

        let mut collected = Vec::new();
        bridge
            .run_control(
                &index,
                (owner, "enhance", scope, Capability::MediaEnhance, deadline),
                false,
                |inv, _| {
                    let mut chunks: Chunks<'_> = inv.chunks(ChunkMode::Export)?;
                    chunks.offer(0, b"chunk-0")?;
                    assert_eq!(chunks.offer(1, b"chunk-1"), Err(ErrorCode::Backpressure));
                    assert_eq!(chunks.offer(2, b"chunk-2"), Err(ErrorCode::OutOfWindow));
                    collected.push(chunks.take()?.unwrap());
                    for (idx, payload) in [(1, &b"chunk-1"[..]), (2, &b"chunk-2"[..])] {
                        chunks.offer(idx, payload)?;
                        collected.push(chunks.take()?.unwrap());
                    }
                    Ok(br#"{"ok":[]}"#.to_vec())
                },
                |_| (),
            )
            .unwrap();
        assert_eq!(
            collected,
            vec![
                (0, b"chunk-0".to_vec()),
                (1, b"chunk-1".to_vec()),
                (2, b"chunk-2".to_vec())
            ]
        );

        let oversized = vec![b' '; MESSAGE_LIMIT + 1];
        assert_eq!(
            run_notify(&mut bridge, &index, owner, scope, deadline, move |_, _| Ok(
                oversized
            )),
            Err(ErrorCode::QuotaExceeded)
        );
        assert!(bridge.is_empty() && player.phase() == Phase::Playing);
    }

    #[test]
    fn fault_in_one_plugin_does_not_interrupt_native_player_or_sibling_plugin() {
        let (index, owners, mut player, load, scope, deadline, mut bridge, subs) =
            setup_bridge(&["sample.faulty", "sample.healthy"]);
        let ([faulty, healthy], [sub_faulty, sub_healthy]) =
            ([&owners[0], &owners[1]], [&subs[0], &subs[1]]);

        assert_eq!(
            run_notify(&mut bridge, &index, faulty, scope, deadline, |_, _| Err(
                ErrorCode::Timeout
            )),
            Err(ErrorCode::Timeout)
        );
        assert_eq!(sub_faulty.check(), Err(ErrorCode::Cancelled));
        assert!(sub_healthy.check().is_ok() && player.phase() == Phase::Playing);
        observe_pos(&mut player, load, 25, false);
        bridge.observe_player(&index, &player, load, false, None);
        assert!(matches!(
            bridge.next_event(&index, healthy, sub_healthy).unwrap(),
            Some(HostEvent::StateChanged { .. })
        ));
    }

    #[test]
    fn stop_owner_ignores_stale_registration_and_preserves_newer_runtime_for_same_id() {
        let mut index_v1 = ManifestIndex::default();
        let owner_v1 = index_v1
            .register(&manifest_bytes("sample.reloaded"))
            .unwrap();
        let mut index_v2 = ManifestIndex::default();
        let owner_v2 = index_v2
            .register(&manifest_bytes("sample.reloaded"))
            .unwrap();
        assert_ne!(owner_v1, owner_v2);

        let (mut player, load) = open_player();
        let scope = Scope::normal(7, 1, 1, 1);
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut bridge = PlaybackBridge::default();
        let sub_v2 = bridge
            .start_subscription(&index_v2, &owner_v2, scope, load, deadline)
            .unwrap();

        // Retiring the superseded registration with the same plugin_id must NOT drop owner_v2.
        bridge.stop_owner(&owner_v1);
        assert!(
            !bridge.is_empty(),
            "stop_owner(&owner_v1) must not remove owner_v2"
        );
        assert!(
            sub_v2.check().is_ok(),
            "stop_owner(&owner_v1) must not cancel owner_v2's live subscription"
        );
        observe_pos(&mut player, load, 10, false);
        bridge.observe_player(&index_v2, &player, load, false, None);
        assert!(matches!(
            bridge.next_event(&index_v2, &owner_v2, &sub_v2).unwrap(),
            Some(HostEvent::StateChanged { .. })
        ));

        // Control: stopping the matching owner_v2 does retire and cancel it cleanly.
        bridge.stop_owner(&owner_v2);
        assert!(bridge.is_empty());
        assert_eq!(sub_v2.check(), Err(ErrorCode::Cancelled));
    }
}
