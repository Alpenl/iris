//! Exercise the installed Pulley guest, not just a queue or a mock transport.
use super::*;
use iris_api::v2::{Generation, HostEvent, Id, source::PlaybackSnapshot};
use iris_plugin_host::runtime::Subscription;

const SCOPE: Scope = Scope::normal(7, 8, 9, 5);
const GEN: Generation = Generation {
    media: Id(5),
    seek: Id(0),
    context: Id(9),
};

fn state() -> HostEvent<()> {
    HostEvent::StateChanged {
        generation: GEN,
        snapshot: PlaybackSnapshot {
            media: Some(GEN.media),
            position: 3.,
            duration: 60.,
            ..Default::default()
        },
    }
}

fn read() -> Access {
    Access::local(Capability::ReadState, Requester::User, 5, 1)
}

// The guest advances a private cursor only on byte-exact Window messages.
// Reopening it on each callback, losing a seek or leaking any title traps.
fn recording(events: &[(Generation, HostEvent<()>)], reply: Option<&str>) -> Vec<u8> {
    use std::fmt::Write as _;
    let mut expected = String::new();
    let start = (
        GEN,
        HostEvent::Command {
            id: "start".into(),
            snapshot: None,
        },
    );
    for (generation, body) in std::iter::once(&start).chain(events) {
        let message = HostEvent::Window {
            window: Id(8),
            generation: *generation,
            body: Box::new(body.clone()),
        };
        let bytes = serde_json::to_vec(&message).unwrap();
        for byte in (bytes.len() as u32).to_le_bytes().into_iter().chain(bytes) {
            write!(expected, "\\{byte:02x}").unwrap();
        }
    }
    assert!(expected.len() / 3 < 65536 - 1024);
    let ok = r#"{"ok":[]}"#;
    let reply = reply.unwrap_or(ok);
    let started = pack(64, ok.len() as u32);
    let received = pack(256, reply.len() as u32);
    let wasm = wat::parse_str(format!(
        r#"(module
            (memory (export "memory") 2)
            (data (i32.const 64) {ok:?})
            (data (i32.const 256) {reply:?})
            (data (i32.const 1024) "{expected}")
            (global $cursor (mut i32) (i32.const 1024))
            (global $first (mut i32) (i32.const 1))
            (func (export "iris_abi_version") (result i32) i32.const 2)
            (func (export "iris_alloc") (param i32) (result i32) i32.const 65536)
            (func (export "iris_dealloc") (param i32 i32))
            (func (export "iris_on_event") (param $buf i32) (param $len i32) (result i64)
                global.get $cursor i32.load local.get $len i32.ne if unreachable end
                global.get $cursor i32.const 4 i32.add global.set $cursor
                block $done
                    loop $again
                        local.get $len i32.eqz br_if $done
                        global.get $cursor i32.load8_u local.get $buf i32.load8_u
                        i32.ne if unreachable end
                        global.get $cursor i32.const 1 i32.add global.set $cursor
                        local.get $buf i32.const 1 i32.add local.set $buf
                        local.get $len i32.const 1 i32.sub local.set $len
                        br $again
                    end
                end
                global.get $first if
                    i32.const 0 global.set $first i64.const {started} return
                end
                i64.const {received}))"#
    ))
    .unwrap();
    let manifest = serde_json::json!({
        "id":"probe.playback","name":"Read playback","version":"0.0.1",
        "api_version":"0.0.9","entry":"plugin.wasm","protocol":2,"abi":2,
        "commands":[{"id":"start","title":"Start"}],
        "subscribe_events":["seeked","media_ended","media_closed"],
        "permissions":["read_state","notifications"]
    });
    archive(&manifest, &wasm)
}

struct View {
    // Drop workers and the package before retiring the installation directory.
    executor: Executor,
    runtime: Runtime,
    index: ManifestIndex,
    grant: Binding,
    package: InstalledPackage,
    fixture: Fixture,
}

impl View {
    fn new(events: &[(Generation, HostEvent<()>)], reply: Option<&str>) -> Self {
        let (fixture, package) = Fixture::install(&recording(events, reply));
        let mut index = ManifestIndex::default();
        let owner = index.register_installed(&package).unwrap();
        let mut runtime = Runtime::enabled(owner, SCOPE);
        let grant = runtime
            .grant(&index, Requester::User, read(), later())
            .unwrap();
        assert_eq!(
            runtime
                .subscribe(&index, SCOPE, &grant, read(), GEN, later())
                .err(),
            Some(ErrorCode::Denied)
        );
        let mut executor = Executor::new().unwrap();
        let job = runtime
            .command(&index, "start", &grant, SCOPE, read(), later())
            .unwrap();
        let result = executor.execute(&package, &fixture, job);
        runtime
            .finish(&index, result, SCOPE, read(), |commands| {
                assert!(commands.is_empty());
            })
            .unwrap();
        Self {
            executor,
            runtime,
            index,
            grant,
            package,
            fixture,
        }
    }

    fn subscribe(&mut self) -> Subscription {
        self.runtime
            .subscribe(&self.index, SCOPE, &self.grant, read(), GEN, later())
            .unwrap()
    }

    fn publish(&mut self, ticket: &Subscription, event: &HostEvent<()>) -> Result<(), ErrorCode> {
        self.runtime.publish_to(&self.index, SCOPE, ticket, event)
    }

    fn deliver(&mut self, ticket: &Subscription) -> Result<bool, ErrorCode> {
        self.executor.deliver_playback(
            &self.package,
            &self.fixture,
            &mut self.runtime,
            &self.index,
            SCOPE,
            ticket,
        )
    }
}

#[test]
fn a_subscription_cannot_choose_another_load_or_forward_its_snapshot() {
    let mut view = View::new(&[], None);
    assert_eq!(
        view.runtime.publish(&view.index, SCOPE, &state()),
        Err(ErrorCode::Denied)
    );
    let other = Generation {
        media: Id(6),
        ..GEN
    };
    assert_eq!(
        view.runtime
            .subscribe(&view.index, SCOPE, &view.grant, read(), other, later())
            .err(),
        Some(ErrorCode::StaleHandle)
    );
    let ticket = view.subscribe();
    let mut event = state();
    let HostEvent::StateChanged { snapshot, .. } = &mut event else {
        unreachable!()
    };
    snapshot.media = Some(other.media);
    assert_eq!(
        view.runtime.publish(&view.index, SCOPE, &event),
        Err(ErrorCode::StaleHandle)
    );
    assert!(
        view.runtime
            .snapshot(&view.index, SCOPE, &ticket)
            .unwrap()
            .is_none()
    );
    assert!(
        view.runtime
            .next_event(&view.index, SCOPE, &ticket)
            .unwrap()
            .is_none()
    );
}

#[test]
fn an_approved_command_without_loaded_media_cannot_reserve_a_feed() {
    let mut view = View::new(&[], None);
    view.runtime.reload(VIEW);
    let grant = view
        .runtime
        .grant(&view.index, Requester::User, read(), later())
        .unwrap();
    let command = view
        .runtime
        .command(&view.index, "start", &grant, VIEW, read(), later())
        .unwrap();
    assert!(view.runtime.session().is_active());
    let unloaded = Generation {
        media: Id(0),
        ..GEN
    };
    assert_eq!(
        view.runtime
            .subscribe(&view.index, VIEW, &grant, read(), unloaded, later())
            .err(),
        Some(ErrorCode::Denied)
    );
    drop(command);
}

#[test]
fn the_same_guest_receives_redacted_play_pause_seek_resume_end_and_close_in_order() {
    let sought = Generation { seek: Id(1), ..GEN };
    let paused = |position| HostEvent::Tick {
        generation: GEN,
        position,
        duration: 60.,
        paused: true,
    };
    let expected = [
        (GEN, state()),
        (GEN, paused(5.)),
        (
            sought,
            HostEvent::Seeked {
                generation: sought,
                position: 17.,
            },
        ),
        (
            sought,
            HostEvent::Tick {
                generation: sought,
                position: 18.,
                duration: 60.,
                paused: false,
            },
        ),
        (sought, HostEvent::MediaEnded { generation: sought }),
        (sought, HostEvent::MediaClosed { generation: sought }),
    ];
    let mut view = View::new(&expected, None);
    let ticket = view.subscribe();
    assert!(view.subscribe().same_subscription(&ticket));
    assert_eq!(view.deliver(&ticket), Ok(false));
    let mut opening = state();
    let HostEvent::StateChanged { snapshot, .. } = &mut opening else {
        unreachable!()
    };
    snapshot.title = Some("not part of the callback".into());
    snapshot.uri = Some("private:local".into());
    snapshot.volume = 0.25;
    view.publish(&ticket, &opening).unwrap();
    assert_eq!(view.deliver(&ticket), Ok(true));
    for n in 0..200 {
        view.publish(&ticket, &paused(3. + n as f64 / 100.))
            .unwrap();
    }
    view.publish(&ticket, &expected[1].1).unwrap();
    let snapshot = view
        .runtime
        .snapshot(&view.index, SCOPE, &ticket)
        .unwrap()
        .unwrap();
    assert!(snapshot.paused && snapshot.position == 5.);
    assert!(snapshot.uri.is_none() && snapshot.title.is_none());
    for (_, event) in &expected[2..] {
        view.publish(&ticket, event).unwrap();
    }
    assert!(
        view.runtime
            .snapshot(&view.index, SCOPE, &ticket)
            .unwrap()
            .is_none()
    );
    for _ in &expected[1..] {
        assert_eq!(view.deliver(&ticket), Ok(true));
    }
    assert_eq!(ticket.check(), Err(ErrorCode::Cancelled));
    assert!(view.deliver(&ticket).is_err());
}

#[test]
fn a_reopened_feed_discards_old_producers_and_other_workers_without_draining_it() {
    let mut view = View::new(&[(GEN, state())], None);
    let old = view.subscribe();
    old.cancel();
    let live = view.subscribe();
    assert!(!old.same_subscription(&live));
    assert_eq!(view.publish(&old, &state()), Err(ErrorCode::StaleHandle));
    assert_eq!(view.deliver(&live), Ok(false));
    view.publish(&live, &state()).unwrap();
    assert_eq!(view.deliver(&old), Err(ErrorCode::StaleHandle));
    let mut idle = Executor::new().unwrap();
    assert_eq!(
        idle.deliver_playback(
            &view.package,
            &view.fixture,
            &mut view.runtime,
            &view.index,
            SCOPE,
            &live
        ),
        Err(ErrorCode::Denied)
    );
    // Even a live control with matching package bytes and numeric view
    // identifiers cannot consume another worker's subscription.
    let mut other = View::new(&[(GEN, state())], None);
    assert_eq!(
        other.executor.deliver_playback(
            &other.package,
            &other.fixture,
            &mut view.runtime,
            &view.index,
            SCOPE,
            &live
        ),
        Err(ErrorCode::StaleHandle)
    );
    for changed in [
        Scope::normal(77, 8, 9, 5),
        Scope::normal(7, 88, 9, 5),
        Scope::normal(7, 8, 99, 5),
        Scope::normal(7, 8, 9, 6),
        Scope::Private,
        Scope::Safe,
    ] {
        assert_eq!(
            view.executor.deliver_playback(
                &view.package,
                &view.fixture,
                &mut view.runtime,
                &view.index,
                changed,
                &live
            ),
            Err(ErrorCode::StaleHandle)
        );
    }
    assert_eq!(view.deliver(&live), Ok(true));
    assert_eq!(view.deliver(&live), Ok(false));
}

#[test]
fn a_control_opened_with_another_grant_cannot_inherit_the_playback_feed() {
    let mut view = View::new(&[(GEN, state())], None);
    let ticket = view.subscribe();
    view.publish(&ticket, &state()).unwrap();
    let notice = access();
    let grant = view
        .runtime
        .grant(&view.index, Requester::User, notice, later())
        .unwrap();
    let job = view
        .runtime
        .command(&view.index, "start", &grant, SCOPE, notice, later())
        .unwrap();
    let response = view.executor.execute(&view.package, &view.fixture, job);
    view.runtime
        .finish(&view.index, response, SCOPE, notice, |_| ())
        .unwrap();
    assert_eq!(view.deliver(&ticket), Err(ErrorCode::Denied));
    // The stale consumer did not drain the playback queue.
    assert!(matches!(
        view.runtime.next_event(&view.index, SCOPE, &ticket),
        Ok(Some(HostEvent::StateChanged { .. }))
    ));
    view.runtime.revoke(Capability::ReadState);
    assert_eq!(ticket.check(), Err(ErrorCode::Cancelled));
    assert_eq!(view.publish(&ticket, &state()), Err(ErrorCode::Denied));
    assert!(view.runtime.session().is_active());
}

#[test]
fn queued_events_cannot_survive_regrant_media_change_view_close_or_profile_drop() {
    let mut view = View::new(&[(GEN, state())], None);
    let old = view.subscribe();
    view.publish(&old, &state()).unwrap();
    view.grant = view
        .runtime
        .grant(&view.index, Requester::User, read(), later())
        .unwrap();
    assert_eq!(old.check(), Err(ErrorCode::Cancelled));
    let replacement = view.subscribe();
    view.publish(&replacement, &state()).unwrap();
    // An approval alone never transfers the old guest's private state.
    assert_eq!(view.deliver(&replacement), Err(ErrorCode::StaleHandle));
    view.runtime.reload(Scope::normal(7, 8, 9, 6));
    assert_eq!(replacement.check(), Err(ErrorCode::Cancelled));
    assert!(view.deliver(&replacement).is_err());
    let mut second = View::new(&[(GEN, state())], None);
    let ticket = second.subscribe();
    second.publish(&ticket, &state()).unwrap();
    second.runtime.disable();
    assert_eq!(ticket.check(), Err(ErrorCode::Cancelled));
    assert!(second.deliver(&ticket).is_err());
    let mut third = View::new(&[(GEN, state())], None);
    let ticket = third.subscribe();
    third.publish(&ticket, &state()).unwrap();
    drop(third);
    assert_eq!(ticket.check(), Err(ErrorCode::Cancelled));
}

#[test]
fn no_event_effects_or_delivery_after_package_revocation() {
    let notice = r#"{"ok":[{"command":"show_toast","message":"not a user command"}]}"#;
    let mut view = View::new(&[(GEN, state())], Some(notice));
    let access = access();
    let binding = view
        .runtime
        .grant(&view.index, Requester::User, access, later())
        .unwrap();
    assert_eq!(
        view.runtime
            .subscribe(&view.index, SCOPE, &binding, access, GEN, later())
            .err(),
        Some(ErrorCode::Denied)
    );
    let ticket = view.subscribe();
    view.publish(&ticket, &state()).unwrap();
    assert_eq!(view.deliver(&ticket), Err(ErrorCode::Denied));
    assert_eq!(ticket.check(), Err(ErrorCode::Cancelled));
    let mut revoked = View::new(&[(GEN, state())], None);
    let ticket = revoked.subscribe();
    revoked.publish(&ticket, &state()).unwrap();
    revoked.fixture.revoked = true;
    assert_eq!(revoked.deliver(&ticket), Err(ErrorCode::Denied));
    assert_eq!(ticket.check(), Err(ErrorCode::Cancelled));
}
