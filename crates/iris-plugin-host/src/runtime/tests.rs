use super::*;
use iris_api::v2::{CHUNK_LIMIT, Generation, Id, source::PlaybackSnapshot};
use std::time::Duration;

// A static, published v2 registration. No Wasm engine or script is installed.
const META: &str = r#"{
  "id":"probe.control","name":"Control","version":"0.0.1","api_version":"0.0.9",
  "protocol":2,"abi":2,"entry":"plugin.wasm",
  "permissions":["read_state","notifications","media_enhance"],
  "subscribe_events":["seeked","media_closed"],
  "commands":[{"id":"probe.show","title":"Show"}]
}"#;
const VIEW: Scope = Scope::normal(1, 2, 3, 4);
const GEN: Generation = Generation {
    media: Id(4),
    seek: Id(1),
    context: Id(7),
};
const EMPTY: &[u8] = br#"{"ok":[]}"#;
const TOAST: &[u8] = br#"{"ok":[{"command":"show_toast","message":"Done"}]}"#;

#[test]
fn an_overlay_reply_is_one_bounded_passive_layer_for_the_approved_command() {
    let grid = r#"{"kind":"grid","cols":3,"rows":3}"#;
    let command = Some("grid");
    let overlay = Capability::UiOverlay;
    let layer = |nodes: &str| format!(r#"{{"command":"set_overlay","nodes":[{nodes}]}}"#);
    let reply = |items: &str| format!(r#"{{"ok":[{items}]}}"#).into_bytes();
    let valid = reply(&layer(grid));
    assert!(decode(&valid, overlay, command).is_ok());
    assert!(decode(&reply(&layer("")), overlay, command).is_ok());
    assert!(decode(&valid, Capability::Notifications, command).is_err());
    assert!(decode(&valid, overlay, None).is_err());
    let dense = grid.replace('3', "32");
    let full = vec![dense.as_str(); 32].join(",");
    assert!(decode(&reply(&layer(&full)), overlay, command).is_ok());
    assert_eq!(
        decode(&reply(&layer(&format!("{full},{grid}"))), overlay, command).err(),
        Some(ErrorCode::QuotaExceeded)
    );
    for nodes in [
        grid.replace("3", "0"),
        grid.replace("3", "255"),
        r#"{"kind":"line","x1":0.0,"y1":0.0,"x2":1.1,"y2":0.0}"#.to_owned(),
        r#"{"kind":"crosshair","x":0.5,"y":0.5,"size":0.1,"opacity":1.5}"#.to_owned(),
        r#"{"kind":"text","x":0.1,"y":0.1,"text":"ab\u202ecd"}"#.to_owned(),
        r#"{"kind":"text","x":0.1,"y":0.1,"text":"ab\u2029cd"}"#.to_owned(),
        r#"{"kind":"circle","x":0.1,"y":0.1,"r":-0.5}"#.to_owned(),
        r#"{"kind":"polyline","points":[[0.5,0.1],[0.6,1.1]]}"#.to_owned(),
        r#"{"kind":"bars","x":0.1,"y":0.1,"w":0.1,"h":0.1,"values":[-0.1]}"#.to_owned(),
        r#"{"kind":"button","x":0,"y":0,"id":"go","action_id":"go","label":"Go"}"#.to_owned(),
        vec![grid; 1024].join(","),
    ] {
        assert!(decode(&reply(&layer(&nodes)), overlay, command).is_err());
    }
    for effects in [
        String::new(),
        format!("{},{}", layer(grid), layer("")),
        format!(
            r#"{},{{"command":"show_toast","message":"no"}}"#,
            layer(grid)
        ),
    ] {
        assert!(decode(&reply(&effects), overlay, command).is_err());
    }
}

#[test]
fn only_one_empty_comparison_modal_is_a_request_and_only_for_ui_modal() {
    let open = r#"{"command":"open_modal","modal":{"id":"photo_compare","title":"Photos"}}"#;
    let reply = |items: &str| format!(r#"{{"ok":[{items}]}}"#).into_bytes();
    let granted = Capability::UiModal;
    let command = Some(PHOTO_COMPARE);
    assert!(decode(&reply(open), granted, command).is_ok());
    assert!(decode(&reply(open), Capability::Notifications, command).is_err());
    assert!(decode(&reply(open), Capability::Annotations, command).is_err());
    assert!(decode(&reply(open), Capability::UiDockPanel, command).is_err());
    for denied in [
        String::new(),
        format!("{open},{open}"),
        format!(r#"{open},{{"command":"show_toast","message":"no"}}"#),
        open.replace(PHOTO_COMPARE, "settings"),
        open.replace("Photos", "  "),
        open.replace("Photos", &"x".repeat(81)),
        open.replace("Photos", "x\\u202ey"),
        open.replace(r#""title":"#, r#""hide_footer":true,"title":"#),
        open.replace(r#""title":"#, r#""submit_label":"yes","title":"#),
    ] {
        assert!(
            decode(&reply(&denied), granted, command).is_err(),
            "{denied}"
        );
    }
    assert!(decode(TOAST, granted, command).is_err());
}

#[test]
fn a_dock_panel_reply_requires_the_original_command_and_its_authority() {
    let open = br#"{"ok":[{"command":"open_dock_panel","panel_id":"notes"}]}"#;
    let panel = Capability::UiDockPanel;
    assert!(decode(open, panel, Some("notes")).is_ok());
    assert!(decode(open, panel, None).is_err());
    assert!(decode(open, panel, Some("other")).is_err());
    assert!(decode(open, Capability::UiModal, Some(PHOTO_COMPARE)).is_err());
    assert!(decode(open, Capability::ReadState, Some("notes")).is_err());
    assert!(decode(open, Capability::Notifications, Some("notes")).is_err());
    let extra = br#"{"ok":[{"command":"open_dock_panel","panel_id":"notes","widgets":[]}]}"#;
    assert!(decode(extra, panel, Some("notes")).is_err());
}

#[test]
fn a_generic_control_transport_cannot_supply_a_comparison_reply() {
    let declaration = META
        .replace("notifications", "ui_modal")
        .replace("probe.show", PHOTO_COMPARE);
    let mut index = ManifestIndex::default();
    let owner = index.register(declaration.as_bytes()).unwrap();
    let mut control = Runtime::enabled(owner, VIEW);
    let access = user(Capability::UiModal);
    let grant = control
        .grant(&index, Requester::User, access, later())
        .unwrap();
    assert!(matches!(
        control.command(&index, PHOTO_COMPARE, &grant, VIEW, access, later()),
        Err(ErrorCode::Denied)
    ));
    assert!(!control.session().is_active());
}

fn later() -> Instant {
    Instant::now() + Duration::from_secs(60)
}
fn user(capability: Capability) -> Access {
    Access::local(capability, Requester::User, 9, 1)
}
fn setup() -> (ManifestIndex, Registration, Runtime) {
    let mut index = ManifestIndex::default();
    let registration = index.register(META.as_bytes()).unwrap();
    let runtime = Runtime::enabled(registration.clone(), VIEW);
    (index, registration, runtime)
}
fn grant(runtime: &mut Runtime, index: &ManifestIndex, capability: Capability) -> Binding {
    runtime
        .grant(index, Requester::User, user(capability), later())
        .unwrap()
}
fn job(runtime: &mut Runtime, index: &ManifestIndex, binding: &Binding) -> Invocation {
    runtime
        .command(
            index,
            "probe.show",
            binding,
            VIEW,
            binding.access(),
            later(),
        )
        .unwrap()
}
fn activate(runtime: &mut Runtime, index: &ManifestIndex, binding: &Binding) -> CancelToken {
    let invoke = job(runtime, index, binding);
    let worker = invoke.call().worker().clone();
    let completion = invoke.exchange(|_, event| {
        assert!(matches!(event,HostEvent::Command{id,snapshot:None} if id=="probe.show"));
        Ok(EMPTY.to_vec())
    });
    runtime
        .finish(index, completion, VIEW, binding.access(), |commands| {
            assert!(commands.is_empty())
        })
        .unwrap();
    worker
}

#[test]
fn a_hundred_inert_declarations_and_a_single_lazy_instance() {
    let mut index = ManifestIndex::default();
    assert_eq!(index.declarations().len(), 0);
    for i in 0..100 {
        index
            .register(
                META.replace("probe.control", &format!("probe.pkg{i}"))
                    .as_bytes(),
            )
            .unwrap();
    }
    assert_eq!(index.declarations().len(), 100);
    let registration = index.declarations().next().unwrap().0.clone();
    for restricted in [Scope::Private, Scope::Safe] {
        let mut runtime = Runtime::enabled(registration.clone(), restricted);
        assert!(
            runtime
                .grant(
                    &index,
                    Requester::User,
                    user(Capability::ReadState),
                    later()
                )
                .is_err()
        );
        assert!(!runtime.session().is_active());
    }
    let mut runtime = Runtime::enabled(registration, VIEW);
    let binding = grant(&mut runtime, &index, Capability::ReadState);
    assert_eq!(
        runtime
            .subscribe(
                &index,
                VIEW,
                &binding,
                user(Capability::ReadState),
                GEN,
                later()
            )
            .err(),
        Some(ErrorCode::Denied)
    );
    assert!(
        runtime
            .command(&index, "unknown", &binding, VIEW, binding.access(), later())
            .is_err()
    );
    assert!(!runtime.session().is_active());
    let first = job(&mut runtime, &index, &binding);
    assert!(first.call().starts_worker());
    let worker = first.call().worker().clone();
    let result = first.exchange(|_, _| Ok(EMPTY.to_vec()));
    runtime
        .finish(&index, result, VIEW, binding.access(), |_| {})
        .unwrap();
    let pending: Vec<_> = (0..COMMAND_LIMIT)
        .map(|_| job(&mut runtime, &index, &binding))
        .collect();
    assert!(
        pending
            .iter()
            .all(|p| !p.call().starts_worker() && p.call().worker().same_token(&worker))
    );
    assert_eq!(
        runtime
            .command(
                &index,
                "probe.show",
                &binding,
                VIEW,
                binding.access(),
                later()
            )
            .err(),
        Some(ErrorCode::Backpressure)
    );
    drop(pending);
    runtime.expire(&index);
    assert!(activate(&mut runtime, &index, &binding).same_token(&worker));
    runtime.disable();
    assert!(worker.is_cancelled());
}

#[test]
fn regrant_reload_and_removed_registration_cannot_commit_old_results() {
    let (mut index, registration, mut runtime) = setup();
    let notice = grant(&mut runtime, &index, Capability::Notifications);
    let result = job(&mut runtime, &index, &notice).exchange(|_, _| Ok(TOAST.to_vec()));
    let displayed = runtime.finish(
        &index,
        result,
        VIEW,
        notice.access(),
        |items| matches!(items,[HostCommand::ShowToast{message}] if message=="Done"),
    );
    assert_eq!(displayed, Ok(true));
    let old = job(&mut runtime, &index, &notice).exchange(|_, _| Ok(TOAST.to_vec()));
    let fresh = grant(&mut runtime, &index, Capability::Notifications);
    assert_eq!(
        runtime.finish(&index, old, VIEW, fresh.access(), |_| panic!(
            "late notification"
        )),
        Err(ErrorCode::StaleHandle)
    );
    let pending = job(&mut runtime, &index, &fresh);
    let old_worker = pending.call().worker().clone();
    runtime.reload(VIEW);
    assert!(old_worker.is_cancelled());
    let late = pending.exchange(|_, _| panic!("stale work ran"));
    let new = grant(&mut runtime, &index, Capability::Notifications);
    let current = activate(&mut runtime, &index, &new);
    assert!(!runtime.fault(&old_worker));
    assert!(
        runtime
            .finish(&index, late, VIEW, new.access(), |_| panic!("stale effect"))
            .is_err()
    );
    assert!(!current.is_cancelled());
    let result = job(&mut runtime, &index, &new).exchange(|_, _| Ok(TOAST.to_vec()));
    assert!(index.remove(&registration));
    index.register(META.as_bytes()).unwrap();
    assert_eq!(
        runtime.finish(&index, result, VIEW, new.access(), |_| panic!(
            "reinstalled"
        )),
        Err(ErrorCode::StaleHandle)
    );
}

#[test]
fn worker_exit_wakes_all_its_io_before_the_next_owner_tick() {
    let (index, owner, _) = setup();
    let mut session = Session::enabled(owner.clone(), VIEW);
    let mut neighbor = Session::enabled(owner.clone(), VIEW);
    let access = user(Capability::ReadState);
    let issue = |session: &mut Session| {
        session
            .grant(&index, Requester::User, access, later())
            .unwrap();
        session.bind(&index, access).unwrap()
    };
    let binding = issue(&mut session);
    let other = issue(&mut neighbor);
    let begin = |session: &mut Session, binding: &Binding| {
        session
            .begin(&index, binding, VIEW, access, later())
            .unwrap()
    };
    let abandoned = begin(&mut session, &binding);
    let running = begin(&mut session, &binding);
    let queued = begin(&mut session, &binding);
    let sibling = begin(&mut neighbor, &other);
    let reader = running.cancel_token().child().unwrap();
    assert!(session.cancel(&abandoned));
    assert!(!reader.is_cancelled());
    assert!(!running.worker().is_cancelled());
    // The owner cannot tick while waiting for the background worker to exit.
    // A transport already blocked in I/O only observes the operation token.
    running.worker().cancel();
    assert!(
        reader.is_cancelled(),
        "blocked I/O retained after worker exit"
    );
    assert!(running.cancel_token().is_cancelled());
    assert!(queued.cancel_token().is_cancelled());
    assert!(!sibling.cancel_token().is_cancelled());
    assert!(neighbor.is_active());
    session.expire();
    assert!(!session.is_enabled(&owner));
}

#[test]
fn one_timeout_cannot_stop_its_neighbor_and_recursive_commands_are_denied() {
    let (index, registration, mut bad) = setup();
    let mut good = Runtime::enabled(registration, VIEW);
    let read = grant(&mut bad, &index, Capability::ReadState);
    let second = grant(&mut good, &index, Capability::ReadState);
    let neighbor = activate(&mut good, &index, &second);
    let delegated = Access::local(Capability::ReadState, Requester::Plugin(12), 9, 1);
    let binding = bad
        .grant(&index, Requester::User, delegated, later())
        .unwrap();
    assert_eq!(
        bad.command(&index, "probe.show", &binding, VIEW, delegated, later())
            .err(),
        Some(ErrorCode::Denied)
    );
    let timed_out = job(&mut bad, &index, &read);
    let other = job(&mut bad, &index, &read);
    let result = timed_out.exchange(|_, _| Err(ErrorCode::Timeout));
    assert_eq!(
        bad.finish(&index, result, VIEW, read.access(), |_| panic!("timed out")),
        Err(ErrorCode::Timeout)
    );
    assert_eq!(other.check(), Err(ErrorCode::Cancelled));
    assert!(activate(&mut good, &index, &second).same_token(&neighbor));
}

#[test]
fn oversized_recursive_and_ungranted_replies_do_not_reach_effects() {
    let (index, _, mut runtime) = setup();
    let binding = grant(&mut runtime, &index, Capability::ReadState);
    for (packet, error) in [
        (vec![0; MESSAGE_LIMIT + 1], ErrorCode::QuotaExceeded),
        (TOAST.to_vec(), ErrorCode::Denied),
        (
            br#"{"ok":[{"command":"stop_playback"}]}"#.to_vec(),
            ErrorCode::Denied,
        ),
        (br#"{"ok":[],"ok":[]}"#.to_vec(), ErrorCode::InvalidArgument),
        (
            br#"{"error":{"code":-6,"message":"private"}}"#.to_vec(),
            ErrorCode::Timeout,
        ),
    ] {
        let result = job(&mut runtime, &index, &binding).exchange(|_, _| Ok(packet));
        assert_eq!(
            runtime.finish(&index, result, VIEW, binding.access(), |_| panic!(
                "unauthorized"
            )),
            Err(error)
        );
        assert!(runtime.session().is_active());
    }
}

#[test]
fn duplicate_subscriptions_coalesce_ticks_but_keep_a_redacted_snapshot() {
    let (index, _, mut runtime) = setup();
    let read = grant(&mut runtime, &index, Capability::ReadState);
    activate(&mut runtime, &index, &read);
    let ticket = runtime
        .subscribe(
            &index,
            VIEW,
            &read,
            user(Capability::ReadState),
            GEN,
            later(),
        )
        .unwrap();
    let other = runtime
        .subscribe(
            &index,
            VIEW,
            &read,
            user(Capability::ReadState),
            GEN,
            later(),
        )
        .unwrap();
    assert!(ticket.same_subscription(&other));
    let initial = HostEvent::StateChanged {
        generation: GEN,
        snapshot: PlaybackSnapshot {
            uri: Some("private".into()),
            title: Some("secret".into()),
            position: 1.,
            duration: 1000.,
            ..Default::default()
        },
    };
    runtime.publish(&index, VIEW, &initial).unwrap();
    for n in 0..1000 {
        runtime
            .publish(
                &index,
                VIEW,
                &HostEvent::Tick {
                    generation: GEN,
                    position: f64::from(n),
                    duration: 1000.,
                    paused: false,
                },
            )
            .unwrap();
    }
    let state = runtime.snapshot(&index, VIEW, &ticket).unwrap().unwrap();
    assert!(state.title.is_none() && state.uri.is_none());
    assert_eq!(state.position, 999.);
    assert!(matches!(
        runtime.next_event(&index, VIEW, &ticket),
        Ok(Some(HostEvent::StateChanged { .. }))
    ));
    assert!(matches!(
        runtime.next_event(&index, VIEW, &ticket),
        Ok(Some(HostEvent::Tick { position: 999., .. }))
    ));
    assert!(runtime.next_event(&index, VIEW, &ticket).unwrap().is_none());
    assert!(
        runtime
            .snapshot(&index, Scope::normal(1, 2, 30, 4), &ticket)
            .is_err()
    );
    assert_eq!(
        runtime.publish(&index, VIEW, &HostEvent::MediaEnded { generation: GEN }),
        Err(ErrorCode::Denied)
    );
    runtime.revoke(Capability::ReadState);
    assert!(runtime.snapshot(&index, VIEW, &ticket).is_err());
    assert!(runtime.next_event(&index, VIEW, &ticket).is_err());
}

#[test]
fn alternating_signals_fit_between_discrete_events_and_keep_the_latest_state() {
    let (index, _, mut runtime) = setup();
    let read = grant(&mut runtime, &index, Capability::ReadState);
    activate(&mut runtime, &index, &read);
    let ticket = runtime
        .subscribe(&index, VIEW, &read, read.access(), GEN, later())
        .unwrap();
    for pass in 1..=2 {
        for n in 0..1000 {
            let position = f64::from(pass * 1000 + n);
            runtime
                .publish(
                    &index,
                    VIEW,
                    &HostEvent::StateChanged {
                        generation: GEN,
                        snapshot: PlaybackSnapshot {
                            position,
                            duration: 3000.,
                            buffering: n % 2 == 1,
                            ..Default::default()
                        },
                    },
                )
                .unwrap();
            runtime
                .publish(
                    &index,
                    VIEW,
                    &HostEvent::Tick {
                        generation: GEN,
                        position: position + 0.5,
                        duration: 3000.,
                        paused: false,
                    },
                )
                .unwrap();
        }
        runtime
            .publish(
                &index,
                VIEW,
                &HostEvent::Seeked {
                    generation: GEN,
                    position: f64::from(pass),
                },
            )
            .unwrap();
    }
    let snapshot = runtime.snapshot(&index, VIEW, &ticket).unwrap().unwrap();
    assert_eq!(snapshot.position, 2.);
    assert!(snapshot.buffering);
    let mut next = || runtime.next_event(&index, VIEW, &ticket).unwrap();
    for pass in 1..=2 {
        let last = f64::from(pass * 1000 + 999);
        assert!(
            matches!(next(),Some(HostEvent::StateChanged { snapshot,.. }) if snapshot.position == last)
        );
        assert!(matches!(next(),Some(HostEvent::Tick { position,.. }) if position == last + 0.5));
        assert!(
            matches!(next(),Some(HostEvent::Seeked {position,..}) if position == f64::from(pass))
        );
    }
    assert!(next().is_none());
}

#[test]
fn a_full_queue_cannot_leave_a_closed_media_snapshot_live() {
    let (index, _, mut runtime) = setup();
    let read = grant(&mut runtime, &index, Capability::ReadState);
    activate(&mut runtime, &index, &read);
    let ticket = runtime
        .subscribe(&index, VIEW, &read, read.access(), GEN, later())
        .unwrap();
    let state = HostEvent::StateChanged {
        generation: GEN,
        snapshot: PlaybackSnapshot::default(),
    };
    runtime.publish(&index, VIEW, &state).unwrap();
    for n in 1..COMMAND_LIMIT {
        runtime
            .publish(
                &index,
                VIEW,
                &HostEvent::Seeked {
                    generation: GEN,
                    position: n as f64,
                },
            )
            .unwrap();
    }
    let close = HostEvent::MediaClosed { generation: GEN };
    assert_eq!(
        runtime.publish(&index, VIEW, &close),
        Err(ErrorCode::Backpressure)
    );
    assert!(runtime.snapshot(&index, VIEW, &ticket).unwrap().is_none());
    assert_eq!(
        runtime.publish(&index, VIEW, &state),
        Err(ErrorCode::StaleHandle)
    );
    assert!(matches!(
        runtime.next_event(&index, VIEW, &ticket),
        Ok(Some(HostEvent::StateChanged { .. }))
    ));
    runtime.publish(&index, VIEW, &close).unwrap();
    assert!(
        runtime
            .subscribe(&index, VIEW, &read, read.access(), GEN, later())
            .is_err()
    );
    for n in 1..COMMAND_LIMIT {
        assert!(matches!(
            runtime.next_event(&index, VIEW, &ticket),
            Ok(Some(HostEvent::Seeked {position,..})) if position == n as f64
        ));
    }
    assert!(matches!(
        runtime.next_event(&index, VIEW, &ticket),
        Ok(Some(HostEvent::MediaClosed { .. }))
    ));
    assert!(runtime.next_event(&index, VIEW, &ticket).unwrap().is_none());
    assert_eq!(ticket.check(), Err(ErrorCode::Cancelled));
}

#[test]
fn an_unrequested_close_retires_the_feed_without_broadcasting_a_close_event() {
    let declaration = META.replace(",\"media_closed\"", "");
    let mut index = ManifestIndex::default();
    let owner = index.register(declaration.as_bytes()).unwrap();
    let mut runtime = Runtime::enabled(owner, VIEW);
    let read = grant(&mut runtime, &index, Capability::ReadState);
    activate(&mut runtime, &index, &read);
    let ticket = runtime
        .subscribe(&index, VIEW, &read, read.access(), GEN, later())
        .unwrap();
    let state = HostEvent::StateChanged {
        generation: GEN,
        snapshot: PlaybackSnapshot::default(),
    };
    runtime.publish(&index, VIEW, &state).unwrap();
    let stale = Generation {
        media: Id(100),
        ..GEN
    };
    assert!(
        runtime
            .publish(&index, VIEW, &HostEvent::MediaClosed { generation: stale })
            .is_err()
    );
    assert!(ticket.check().is_ok());
    assert_eq!(
        runtime.publish(&index, VIEW, &HostEvent::MediaClosed { generation: GEN }),
        Err(ErrorCode::Denied)
    );
    assert_eq!(ticket.check(), Err(ErrorCode::Cancelled));
    assert!(runtime.next_event(&index, VIEW, &ticket).is_err());
    assert!(runtime.session().is_active());
}

#[test]
fn discrete_events_signal_backpressure_and_older_seeks_never_reenter() {
    let (index, _, mut runtime) = setup();
    let read = grant(&mut runtime, &index, Capability::ReadState);
    activate(&mut runtime, &index, &read);
    let ticket = runtime
        .subscribe(
            &index,
            VIEW,
            &read,
            user(Capability::ReadState),
            GEN,
            later(),
        )
        .unwrap();
    let generation = Generation { seek: Id(2), ..GEN };
    for n in 0..COMMAND_LIMIT {
        runtime
            .publish(
                &index,
                VIEW,
                &HostEvent::Seeked {
                    generation,
                    position: n as f64,
                },
            )
            .unwrap();
    }
    let close = HostEvent::MediaClosed { generation };
    assert_eq!(
        runtime.publish(&index, VIEW, &close),
        Err(ErrorCode::Backpressure)
    );
    assert_eq!(
        runtime.publish(
            &index,
            VIEW,
            &HostEvent::Seeked {
                generation: GEN,
                position: 0.
            }
        ),
        Err(ErrorCode::StaleHandle)
    );
    assert!(matches!(
        runtime.next_event(&index, VIEW, &ticket),
        Ok(Some(HostEvent::Seeked { position: 0., .. }))
    ));
    runtime.publish(&index, VIEW, &close).unwrap();
    assert!(runtime.publish(&index, VIEW, &close).is_err());
    ticket.cancel();
    assert!(runtime.next_event(&index, VIEW, &ticket).is_err());
}

#[test]
fn callbacks_and_cancellation_do_not_cross_reopened_feeds() {
    let (mut index, registration, mut runtime) = setup();
    let read = grant(&mut runtime, &index, Capability::ReadState);
    let worker = activate(&mut runtime, &index, &read);
    let actual = user(Capability::ReadState);
    let wrong_revision = Access::local(Capability::ReadState, Requester::User, 9, 2);
    assert_eq!(
        runtime
            .subscribe(&index, VIEW, &read, wrong_revision, GEN, later())
            .err(),
        Some(ErrorCode::StaleHandle)
    );
    let old = runtime
        .subscribe(&index, VIEW, &read, actual, GEN, later())
        .unwrap();
    old.cancel();
    let new = runtime
        .subscribe(&index, VIEW, &read, actual, GEN, later())
        .unwrap();
    old.cancel();
    assert!(!old.same_subscription(&new));
    runtime
        .publish(
            &index,
            VIEW,
            &HostEvent::Tick {
                generation: GEN,
                position: 4.,
                duration: 7.,
                paused: true,
            },
        )
        .unwrap();
    assert_eq!(
        runtime.next_event(&index, VIEW, &old).err(),
        Some(ErrorCode::StaleHandle)
    );
    assert_eq!(
        runtime.snapshot(&index, VIEW, &old).err(),
        Some(ErrorCode::StaleHandle)
    );
    assert!(runtime.next_event(&index, VIEW, &new).unwrap().is_some());
    assert!(index.remove(&registration));
    runtime.expire(&index);
    assert_eq!(new.check(), Err(ErrorCode::Cancelled));
    assert!(worker.is_cancelled());
}

#[test]
fn withdrawing_one_grant_during_a_call_preserves_other_grants() {
    let (index, _, mut runtime) = setup();
    let state = grant(&mut runtime, &index, Capability::ReadState);
    let worker = activate(&mut runtime, &index, &state);
    let notification = grant(&mut runtime, &index, Capability::Notifications);
    let completion = job(&mut runtime, &index, &notification).exchange(|running, _| {
        runtime.revoke(Capability::Notifications);
        assert_eq!(running.check(), Err(ErrorCode::Cancelled));
        Ok(TOAST.to_vec())
    });
    assert_eq!(
        runtime.finish(&index, completion, VIEW, notification.access(), |_| panic!(
            "late effect"
        )),
        Err(ErrorCode::Denied)
    );
    assert!(worker.same_token(&activate(&mut runtime, &index, &state)));
}

#[test]
fn sustained_export_backpressure_preserves_sequence_and_reload_discards_a_preview() {
    let (index, _, mut runtime) = setup();
    let media = grant(&mut runtime, &index, Capability::MediaEnhance);
    let reply = job(&mut runtime, &index, &media).exchange(|job, _| {
        let mut export = job.chunks(ChunkMode::Export)?;
        export.offer(0, &0_u64.to_le_bytes())?;
        for n in 1..=1024_u64 {
            let bytes = n.to_le_bytes();
            for _ in 0..4 {
                assert_eq!(export.offer(n, &bytes), Err(ErrorCode::Backpressure));
            }
            assert_eq!(
                export.take()?,
                Some((n - 1, (n - 1).to_le_bytes().to_vec()))
            );
            export.offer(n, &bytes)?;
        }
        assert_eq!(
            export.take()?,
            Some((1024, 1024_u64.to_le_bytes().to_vec()))
        );
        assert!(export.take()?.is_none());
        Ok(EMPTY.to_vec())
    });
    runtime
        .finish(&index, reply, VIEW, media.access(), |_| ())
        .unwrap();
    let late = job(&mut runtime, &index, &media).exchange(|job, _| {
        let mut preview = job.chunks(ChunkMode::Preview)?;
        preview.offer(19, b"old frame")?;
        runtime.reload(VIEW);
        assert_eq!(preview.take(), Err(ErrorCode::Cancelled));
        assert_eq!(preview.offer(20, b"old source"), Err(ErrorCode::Cancelled));
        Ok(EMPTY.to_vec())
    });
    let fresh = grant(&mut runtime, &index, Capability::MediaEnhance);
    assert!(
        runtime
            .finish(&index, late, VIEW, fresh.access(), |_| panic!(
                "late preview"
            ))
            .is_err()
    );
    assert!(!runtime.session().is_active());
}

#[test]
fn one_binary_slot_drops_old_previews_but_never_skips_export_data() {
    let (index, _, mut runtime) = setup();
    let media = grant(&mut runtime, &index, Capability::MediaEnhance);
    for mode in [ChunkMode::Preview, ChunkMode::Export] {
        let reply = job(&mut runtime, &index, &media).exchange(|job, _| {
            let mut queue = job.chunks(mode)?;
            assert_eq!(
                queue.offer(0, &vec![0; CHUNK_LIMIT + 1]),
                Err(ErrorCode::QuotaExceeded)
            );
            queue.offer(0, b"first")?;
            if mode == ChunkMode::Export {
                assert_eq!(queue.offer(2, b"gap"), Err(ErrorCode::OutOfWindow));
                assert_eq!(queue.offer(1, b"second"), Err(ErrorCode::Backpressure));
                assert_eq!(queue.take()?, Some((0, b"first".to_vec())));
            }
            queue.offer(1, b"second")?;
            assert_eq!(queue.offer(0, b"stale"), Err(ErrorCode::StaleHandle));
            assert_eq!(queue.take()?, Some((1, b"second".to_vec())));
            drop(queue);
            assert!(job.chunks(mode).is_err());
            Ok(EMPTY.to_vec())
        });
        runtime
            .finish(&index, reply, VIEW, media.access(), |_| {})
            .unwrap();
    }
    let interrupted = job(&mut runtime, &index, &media).exchange(|job, _| {
        let mut queue = job.chunks(ChunkMode::Export)?;
        queue.offer(0, b"unconsumed")?;
        Ok(EMPTY.to_vec())
    });
    assert_eq!(
        runtime.finish(&index, interrupted, VIEW, media.access(), |_| panic!(
            "premature ack"
        )),
        Err(ErrorCode::Cancelled)
    );
}
