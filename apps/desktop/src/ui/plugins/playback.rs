//! One isolated, explicitly requested desktop playback exercise. Only the
//! devtools test target compiles this adapter. Runtime owns the sole grant.
#[path = "playback/fixture.rs"]
mod fixture;
#[path = "playback/tests.rs"]
mod tests;

pub(super) use fixture::eligible;
use fixture::{Desk, matches_declaration};
use iris_app::{LoadId, Phase, Player, State};
use iris_base::rt::{ThreadRole, spawn_thread};
use iris_plugin_host::{
    Capability,
    catalog::LocalTrust,
    grants::{Access, Requester, Scope},
    highlights::{ErrorCode, Generation, HostEvent, Id},
    install::{InstalledPackage, SelectedRelease},
    manifest::Registration,
    runtime::{Runtime, Subscription},
    wasm::Executor,
};
use std::{
    sync::mpsc::{RecvTimeoutError, SyncSender, sync_channel},
    thread::JoinHandle,
    time::{Duration, Instant},
};

// Each guest has one view and one load. The handles can repeat in a fresh
// instance, so every callback must still match the app's opaque LoadId.
const FIRST: Generation = Generation {
    media: Id(1),
    context: Id(1),
    seek: Id(0),
};

struct Review {
    profile: (u64, u64),
    owner: Registration,
    selection: SelectedRelease,
    window: u64,
    load: LoadId,
}

enum Decision {
    Decline,
    ReadCurrentPlayback,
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

struct Observer {
    request: Review,
    runtime: Runtime,
    executor: Executor,
    subscription: Subscription,
    clock: Option<Clock>,
    initial: bool,
}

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

// A real epoch timer also bounds a guest that stops returning control.
struct Clock {
    stop: SyncSender<()>,
    timer: Option<JoinHandle<()>>,
}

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

impl Drop for Clock {
    fn drop(&mut self) {
        let _ = self.stop.try_send(());
        if let Some(timer) = self.timer.take() {
            let _ = timer.join();
        }
    }
}
