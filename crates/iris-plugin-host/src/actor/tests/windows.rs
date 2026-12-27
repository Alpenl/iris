use super::*;

#[test]
fn multi_window_advance_close_and_reopen_enforce_isolation_and_cap() {
    let shared = Mailbox::new(
        "windows".into(),
        Role::Control,
        Generation::default(),
        BTreeSet::new(),
        Ledger::default(),
        Arc::new(Reject),
        Arc::new(|| {}),
    )
    .unwrap();
    let first = Generation {
        media: Id(1),
        seek: Id(5),
        ..Generation::default()
    };
    for id in 1..=crate::MAX_PLUGIN_WINDOWS as u64 {
        shared.open_window(Id(id), first).unwrap();
    }
    assert_eq!(shared.open_window(Id(1), first), Err(ErrorCode::BadState));
    assert_eq!(
        shared.open_window(Id(crate::MAX_PLUGIN_WINDOWS as u64 + 1), first),
        Err(ErrorCode::QuotaExceeded)
    );
    let a = shared.io_context(None, Some(Id(1))).unwrap();
    let b_live = shared.io_context(None, Some(Id(2))).unwrap();
    let global = shared.io_context(None, None).unwrap();
    let tick = serde_json::to_vec(&iris_api::v2::HostEvent::<serde_json::Value>::Tick {
        generation: first,
        position: 1.0,
        duration: 10.0,
        paused: false,
    })
    .unwrap();
    shared.send_window(Id(1), first, tick.clone()).unwrap();
    shared.send_window(Id(2), first, tick.clone()).unwrap();
    let next = Generation {
        media: Id(2),
        ..Generation::default()
    };
    shared.advance_window(Id(1), next).unwrap();
    assert!(a.cancel.is_cancelled());
    assert!(!b_live.cancel.is_cancelled());
    assert!(!global.cancel.is_cancelled());
    assert!(
        shared
            .current_generation_for_scope(Some(Id(1)), first, crate::scope::EventScope::Exact)
            .is_none()
    );
    assert!(
        shared
            .current_generation_for_scope(Some(Id(1)), next, crate::scope::EventScope::Exact)
            .is_some()
    );
    assert!(
        shared
            .current_generation_for_scope(Some(Id(2)), first, crate::scope::EventScope::Exact)
            .is_some()
    );
    assert!(matches!(shared.next(), Some(Message::Sweep)));
    assert!(matches!(
        shared.next(),
        Some(Message::Event {
            window: Some(Id(2)),
            ..
        })
    ));
    assert_eq!(
        shared.send_window(Id(1), first, tick.clone()),
        Err(ErrorCode::StaleHandle)
    );
    assert_eq!(
        shared.advance_window(Id(1), first),
        Err(ErrorCode::StaleHandle)
    );
    let current = shared.io_context(None, Some(Id(1))).unwrap();
    shared.close_window(Id(1)).unwrap();
    assert!(current.cancel.is_cancelled());
    assert!(!b_live.cancel.is_cancelled());
    assert!(!global.cancel.is_cancelled());
    assert!(matches!(shared.next(), Some(Message::Sweep)));
    assert!(matches!(
        shared.next(),
        Some(Message::Closed { window: Id(1), .. })
    ));
    assert_eq!(
        shared.send_window(Id(1), next, tick.clone()),
        Err(ErrorCode::StaleHandle)
    );

    // Closing window 1 frees a slot for window 5 while windows 2..=4 remain live.
    let w5 = Id(crate::MAX_PLUGIN_WINDOWS as u64 + 1);
    shared.open_window(w5, first).unwrap();
    let c = shared.io_context(None, Some(w5)).unwrap();
    shared.send_window(w5, first, tick).unwrap();
    assert!(matches!(
        shared.next(),
        Some(Message::Event {
            window: Some(id),
            ..
        }) if id == w5
    ));
    shared.stop();
    assert!(global.cancel.is_cancelled());
    assert!(b_live.cancel.is_cancelled());
    assert!(c.cancel.is_cancelled());
    assert_eq!(shared.ledger.used(None, Resource::Handle), 0);
    assert_eq!(shared.ledger.used(None, Resource::HostBytes), 0);
}

#[test]
fn operation_cancellation_cannot_cross_window_scope() {
    let shared = Arc::new(
        Mailbox::new(
            "windows".into(),
            Role::Control,
            Generation::default(),
            BTreeSet::new(),
            Ledger::default(),
            Arc::new(Reject),
            Arc::new(|| {}),
        )
        .unwrap(),
    );
    let cancel = HttpCancel::default();
    shared.operations.lock().unwrap().insert(
        10,
        PendingOperation {
            cancel: cancel.clone(),
            window: Some(Id(1)),
        },
    );
    let mut bridge = Bridge {
        queue_revision: None,
        shared: shared.clone(),
        io: IoPool::new().unwrap(),
        generation: Generation::default(),
        read: None,
        window: Some(Id(2)),
        request_scope: None,
    };
    assert_eq!(bridge.close(10), Err(ErrorCode::StaleHandle));
    assert!(!cancel.is_cancelled());
    bridge.on_window(Some(Id(1)));
    bridge.close(10).unwrap();
    assert!(cancel.is_cancelled());
    shared.stop();
}

#[test]
fn window_closed_is_delivered_even_after_global_generation_advances() {
    // 1. Deterministic mailbox check: close queued at gen0 survives advance to media=5.
    let shared = Mailbox::new(
        "closed-mailbox".into(),
        Role::Control,
        Generation::default(),
        BTreeSet::new(),
        Ledger::default(),
        Arc::new(Reject),
        Arc::new(|| {}),
    )
    .unwrap();
    shared.open_window(Id(1), Generation::default()).unwrap();
    shared.close_window(Id(1)).unwrap();
    shared
        .advance(Generation {
            media: Id(5),
            ..Generation::default()
        })
        .unwrap();
    assert!(matches!(shared.next(), Some(Message::Sweep)));
    assert!(matches!(
        shared.next(),
        Some(Message::Closed { window: Id(1), .. })
    ));
    shared.stop();

    // 2. End-to-end Actor check: guest records window_closed even when global generation
    //    advances while window_closed is queued behind an in-flight event.
    let reply = r#"{"ok":[{"command":"show_toast","message":"closed"}]}"#;
    let data = reply
        .bytes()
        .map(|b| format!("\\{b:02x}"))
        .collect::<String>();
    let wasm = wat::parse_str(format!(
        r#"(module
        (import "iris_v2" "host_clock" (func $clock (param i32) (result i64)))
        (memory (export "memory") 4 8)
        (global $saw_closed (mut i32) (i32.const 0))
        (data (i32.const 2048) "{data}")
        (data (i32.const 4096) "\7b\22ok\22:[]\7d")
        (func (export "iris_abi_version") (result i32) i32.const 2)
        (func (export "iris_alloc") (param i32) (result i32) i32.const 32768)
        (func (export "iris_dealloc") (param i32 i32))
        (func $contains4 (param $ptr i32) (param $len i32) (param $needle i32) (result i32)
            (local $i i32)
            (block $end (loop $scan
                local.get $i i32.const 4 i32.add local.get $len i32.gt_u br_if $end
                local.get $ptr local.get $i i32.add i32.load align=1 local.get $needle i32.eq
                if i32.const 1 return end
                local.get $i i32.const 1 i32.add local.set $i br $scan))
            i32.const 0)
        (func (export "iris_on_event") (param $ptr i32) (param $len i32) (result i64)
            (local $until i64)
            local.get $ptr local.get $len i32.const {spin} call $contains4
            if
                i32.const 1 call $clock i64.const 40 i64.add local.set $until
                (loop $wait
                    i32.const 1 call $clock local.get $until i64.lt_s br_if $wait)
            end
            local.get $ptr local.get $len i32.const {closed} call $contains4
            if
                i32.const 1 global.set $saw_closed
            end
            local.get $ptr local.get $len i32.const {probe} call $contains4
            global.get $saw_closed i32.and
            if (result i64) i64.const {} else i64.const {} end))"#,
        (2048_u64 << 32) | reply.len() as u64,
        (4096_u64 << 32) | 9,
        spin = i32::from_le_bytes(*b"spin"),
        closed = i32::from_le_bytes(*b"clos"),
        probe = i32::from_le_bytes(*b"prob"),
    ))
    .unwrap();

    let engine = RuntimeEngine::new().unwrap();
    let module = engine
        .compile(&wasm, &iris_base::rt::CancelToken::new())
        .unwrap();
    let ledger = Ledger::default();
    let actor = Actor::spawn(Spawn {
        engine,
        module,
        role: Role::Control,
        owner: "closed-gen".into(),
        grants: BTreeSet::from([Capability::Notifications]),
        ledger,
        io: IoPool::new().unwrap(),
        executor: Arc::new(Reject),
        generation: Generation::default(),
        wake: Arc::new(|| {}),
    })
    .unwrap();
    actor.send(br#"{"event":"init"}"#.to_vec()).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while !actor.initialized() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    actor.open_window(Id(1), Generation::default()).unwrap();
    // Keep the actor busy while close_window is queued and global generation advances.
    actor.send(br#"{"event":"spin"}"#.to_vec()).unwrap();
    actor.close_window(Id(1)).unwrap();
    actor
        .advance(Generation {
            media: Id(5),
            ..Generation::default()
        })
        .unwrap();
    // A toast must target a live window. The closed window cannot receive it.
    actor.open_window(Id(2), Generation::default()).unwrap();
    actor
        .send_window(
            Id(2),
            Generation::default(),
            br#"{"event":"probe"}"#.to_vec(),
        )
        .unwrap();
    let mut saw_closed = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while !saw_closed && std::time::Instant::now() < deadline {
        if let Some(update) = actor.poll()
            && update.commands.iter().any(|c| {
                matches!(
                    c,
                    HostCommand::ShowToast { message } if message == "closed"
                )
            })
        {
            saw_closed = true;
        } else {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    assert!(
        saw_closed,
        "terminal window_closed must not be dropped when global generation advances"
    );
    actor.stop();
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while !actor.is_quiescent() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn concurrent_close_during_open_or_advance_emits_compensating_window_close_to_executor() {
    struct HookExecutor {
        entered: mpsc::SyncSender<()>,
        proceed: Mutex<mpsc::Receiver<()>>,
        pause_next_some: AtomicBool,
        states: Mutex<BTreeMap<Id, Option<Generation>>>,
        events: Mutex<Vec<(Id, Option<Generation>)>>,
    }
    impl Executor for HookExecutor {
        fn prepare(
            &self,
            _: Task,
            _: &BTreeMap<u64, Arc<Blob>>,
            _: TaskContext,
        ) -> Result<Operation, ErrorCode> {
            Err(ErrorCode::Unsupported)
        }
        fn close(&self, _: u64) -> Result<(), ErrorCode> {
            Err(ErrorCode::StaleHandle)
        }
        fn window_changed(&self, window: Id, generation: Option<Generation>) {
            if generation.is_some() && self.pause_next_some.swap(false, Ordering::AcqRel) {
                self.entered.send(()).unwrap();
                self.proceed
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(2))
                    .unwrap();
            }
            self.states.lock().unwrap().insert(window, generation);
            self.events.lock().unwrap().push((window, generation));
        }
        fn stop(&self) {}
    }

    // 1. close_window racing open_window while executor.window_changed(Some) is in flight.
    let (entered_tx, entered_rx) = mpsc::sync_channel(1);
    let (proceed_tx, proceed_rx) = mpsc::sync_channel(1);
    let exec = Arc::new(HookExecutor {
        entered: entered_tx,
        proceed: Mutex::new(proceed_rx),
        pause_next_some: AtomicBool::new(true),
        states: Mutex::new(BTreeMap::new()),
        events: Mutex::new(Vec::new()),
    });
    let shared = Arc::new(
        Mailbox::new(
            "window-race".into(),
            Role::Control,
            Generation::default(),
            BTreeSet::new(),
            Ledger::default(),
            exec.clone(),
            Arc::new(|| {}),
        )
        .unwrap(),
    );
    let gen0 = Generation {
        media: Id(1),
        ..Generation::default()
    };
    let opener_shared = shared.clone();
    let opener = std::thread::spawn(move || opener_shared.open_window(Id(1), gen0));
    entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    shared.close_window(Id(1)).unwrap();
    proceed_tx.send(()).unwrap();
    assert_eq!(opener.join().unwrap(), Err(ErrorCode::StaleHandle));
    assert_eq!(exec.states.lock().unwrap().get(&Id(1)), Some(&None));
    assert_eq!(
        exec.events.lock().unwrap().last(),
        Some(&(Id(1), None)),
        "compensating None must clear zombie Some(gen0) state"
    );

    // 2. close_window racing advance_window while executor.window_changed(Some) is in flight.
    shared.open_window(Id(2), gen0).unwrap();
    assert_eq!(exec.states.lock().unwrap().get(&Id(2)), Some(&Some(gen0)));
    exec.pause_next_some.store(true, Ordering::Release);
    let gen1 = Generation {
        media: Id(2),
        ..Generation::default()
    };
    let advancer_shared = shared.clone();
    let advancer = std::thread::spawn(move || advancer_shared.advance_window(Id(2), gen1));
    entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    shared.close_window(Id(2)).unwrap();
    proceed_tx.send(()).unwrap();
    assert_eq!(advancer.join().unwrap(), Err(ErrorCode::StaleHandle));
    assert_eq!(exec.states.lock().unwrap().get(&Id(2)), Some(&None));
    assert_eq!(exec.events.lock().unwrap().last(), Some(&(Id(2), None)));
    shared.stop();
}

#[test]
fn open_window_with_event_rolls_back_under_backpressure_without_queuing_window_closed() {
    let shared = Mailbox::new(
        "open-rollback".into(),
        Role::Control,
        Generation::default(),
        BTreeSet::new(),
        Ledger::default(),
        Arc::new(Reject),
        Arc::new(|| {}),
    )
    .unwrap();
    let gen0 = Generation::default();
    let ping = br#"{"event":"command","id":"fill","snapshot":null}"#.to_vec();
    let opened = br#"{"event":"window_opened","snapshot":null}"#.to_vec();

    for _ in 0..32 {
        shared.send(ping.clone(), None).unwrap();
    }

    // 10 failed retries with the same window ID must return Backpressure without
    // pushing phantom Message::Closed entries or exhausting the 8-slot close queue.
    for _ in 0..10 {
        assert_eq!(
            shared.open_window_with_event(Id(9), gen0, opened.clone()),
            Err(ErrorCode::Backpressure)
        );
    }
    assert!(
        shared
            .current_generation_for_scope(Some(Id(9)), gen0, crate::scope::EventScope::Exact)
            .is_none()
    );

    // Drain one event so space opens up; retry with the exact same Id(9) succeeds cleanly.
    assert!(matches!(
        shared.next(),
        Some(Message::Event { window: None, .. })
    ));
    shared.open_window_with_event(Id(9), gen0, opened).unwrap();
    assert!(
        shared
            .current_generation_for_scope(Some(Id(9)), gen0, crate::scope::EventScope::Exact)
            .is_some()
    );

    // None of the queued messages may be a phantom Message::Closed for Id(9).
    for _ in 0..32 {
        let msg = shared.next().unwrap();
        assert!(!matches!(msg, Message::Closed { .. }));
    }
    shared.stop();
    assert_eq!(shared.ledger.used(None, Resource::Handle), 0);
    assert_eq!(shared.ledger.used(None, Resource::HostBytes), 0);
}

#[test]
fn context_scoped_io_survives_media_advance_and_clipboard_requires_user_initiated_event() {
    let shared = Mailbox::new(
        "ctx-scope".into(),
        Role::Control,
        Generation::default(),
        BTreeSet::from([Capability::MediaSource]),
        Ledger::default(),
        Arc::new(Reject),
        Arc::new(|| {}),
    )
    .unwrap();
    let gen0 = Generation {
        media: Id(1),
        seek: Id(0),
        context: Id(1),
    };
    let gen_next_media = Generation {
        media: Id(2),
        seek: Id(0),
        context: Id(1),
    };
    let gen_next_context = Generation {
        media: Id(2),
        seek: Id(0),
        context: Id(2),
    };
    shared.open_window(Id(1), gen0).unwrap();
    let media_io = shared.io_context_scoped(None, Some(Id(1)), false).unwrap();
    let ctx_io = shared.io_context_scoped(None, Some(Id(1)), true).unwrap();

    // Media-only advance cancels media_io, preserves ctx_io.
    shared.advance_window(Id(1), gen_next_media).unwrap();
    assert!(media_io.cancel.is_cancelled());
    assert!(!ctx_io.cancel.is_cancelled());
    assert_eq!(
        shared.current_generation_for_scope(
            Some(Id(1)),
            gen0,
            crate::scope::EventScope::ContextScoped
        ),
        Some(gen_next_media)
    );
    // Context-deliverable slot commands (including SetPreset) survive media/seek advance.
    let set_preset = [HostCommand::SetPreset { preset: None }];
    assert!(shared.is_update_deliverable(Some(Id(1)), gen0, &set_preset));

    // Context advance cancels ctx_io and blocks stale SetPreset delivery.
    shared.advance_window(Id(1), gen_next_context).unwrap();
    assert!(ctx_io.cancel.is_cancelled());
    assert_eq!(
        shared.current_generation_for_scope(
            Some(Id(1)),
            gen0,
            crate::scope::EventScope::ContextScoped
        ),
        None
    );
    assert!(!shared.is_update_deliverable(Some(Id(1)), gen0, &set_preset));

    // An incoming delivery and its async completion both have no click authority.
    let send = HostCommand::DeliverText {
        request_id: Id(5),
        dependency: "vendor.notes".into(),
        text: "Hi".into(),
    };
    for (window, clicked, allowed) in [
        (Some(Id(1)), true, true),
        (Some(Id(1)), false, false),
        (None, true, false),
    ] {
        assert_eq!(
            shared
                .validate_commands_detailed(std::slice::from_ref(&send), window, clicked)
                .is_ok(),
            allowed
        );
    }
    assert!(
        shared
            .validate_commands_detailed(&[send.clone(), send], Some(Id(1)), true)
            .is_err()
    );
    // CopyToClipboard is allowed ONLY when user_initiated is true and within a window.
    let copy_cmd = [HostCommand::CopyToClipboard {
        text: "hello".into(),
    }];
    assert!(
        shared
            .validate_commands_detailed(&copy_cmd, Some(Id(1)), true)
            .is_ok()
    );
    assert_eq!(
        shared
            .validate_commands_detailed(&copy_cmd, Some(Id(1)), false)
            .unwrap_err()
            .0,
        ErrorCode::Denied
    );
    // Global/Init (`window == None`) rejects non-global commands before `initialized = true`.
    let toast_cmd = [HostCommand::ShowToast {
        message: "hi".into(),
    }];
    assert_eq!(
        shared
            .validate_commands_detailed(&toast_cmd, None, false)
            .unwrap_err()
            .0,
        ErrorCode::Denied
    );
    let global_cmd = [HostCommand::SetSources {
        sources: Vec::new(),
    }];
    assert!(
        shared
            .validate_commands_detailed(&global_cmd, None, false)
            .is_ok()
    );
    // Sending non-user-interactive event (Tick) with user_initiated=true still stamps false.
    let tick = serde_json::to_vec(&iris_api::v2::HostEvent::<serde_json::Value>::Tick {
        generation: gen_next_context,
        position: 1.0,
        duration: 10.0,
        paused: false,
    })
    .unwrap();
    shared
        .send_window_user(Id(1), gen_next_context, tick, true)
        .unwrap();
    assert!(matches!(shared.next(), Some(Message::Sweep)));
    assert!(matches!(
        shared.next(),
        Some(Message::Event {
            user_initiated: false,
            ..
        })
    ));
    let cmd_evt = br#"{"event":"command","id":"copy","snapshot":null}"#.to_vec();
    shared
        .send_window_user(Id(1), gen_next_context, cmd_evt, true)
        .unwrap();
    assert!(matches!(
        shared.next(),
        Some(Message::Event {
            user_initiated: true,
            ..
        })
    ));
    shared.stop();
}

#[test]
fn wrap_window_event_matches_typed_host_event_wire_format() {
    use iris_api::v2::HostEvent;
    let window = Id(42);
    let generation = Generation {
        media: Id(7),
        seek: Id(3),
        context: Id(11),
    };
    let inner = HostEvent::<serde_json::Value>::Tick {
        generation,
        position: 12.5,
        duration: 120.0,
        paused: false,
    };
    let body_bytes = serde_json::to_vec(&inner).unwrap();
    let wrapped = crate::actor::wrap_window_event(window, generation, &body_bytes).unwrap();
    let decoded: HostEvent<serde_json::Value> = serde_json::from_slice(&wrapped).unwrap();
    let expected: serde_json::Value = serde_json::to_value(&HostEvent::Window {
        window,
        generation,
        body: Box::new(inner),
    })
    .unwrap();
    assert_eq!(serde_json::to_value(&decoded).unwrap(), expected);
}

#[test]
fn control_http_survives_media_advance_and_cancels_on_context_or_request_cancel() {
    use iris_api::v2::task::Task;
    use std::sync::Mutex;

    struct Capture(Arc<Mutex<Vec<(TaskContext, Completion)>>>);
    impl Executor for Capture {
        fn prepare(
            &self,
            _: Task,
            _: &BTreeMap<u64, Arc<Blob>>,
            context: TaskContext,
        ) -> Result<Operation, ErrorCode> {
            let captured = self.0.clone();
            Ok(Operation::deferred(move |done| {
                captured.lock().unwrap().push((context, done));
                Ok(())
            }))
        }
        fn close(&self, _: u64) -> Result<(), ErrorCode> {
            Err(ErrorCode::StaleHandle)
        }
        fn stop(&self) {}
    }

    let sample_http = Task::HttpStart {
        method: "POST".into(),
        url: "https://example.com/sync".into(),
        headers: Vec::new(),
        body_handle: None,
        stream_body: false,
        follow_redirects: false,
        timeout_ms: Some(5000),
        origin_grant: None,
    };
    assert!(super::super::mailbox::is_context_scoped_task(
        Role::Control,
        &sample_http
    ));
    assert!(!super::super::mailbox::is_context_scoped_task(
        Role::Stream,
        &sample_http
    ));
    assert!(super::super::mailbox::is_context_scoped_task(
        Role::Control,
        &Task::ReadLocalFile {
            path: "~/.demo/auth.json".into()
        }
    ));
    // The file executor ends an audio read when its media or track changes.
    assert!(super::super::mailbox::is_context_scoped_task(
        Role::Control,
        &Task::ReadMediaAudio {
            media: Id(1),
            track: 1,
            start_ms: iris_api::v2::WireU64(0),
            duration_ms: 1000,
        }
    ));

    let captured = Arc::new(Mutex::new(Vec::new()));
    let shared = Arc::new(
        Mailbox::new(
            "control-http-scope".into(),
            Role::Control,
            Generation::default(),
            BTreeSet::new(),
            Ledger::default(),
            Arc::new(Capture(captured.clone())),
            Arc::new(|| {}),
        )
        .unwrap(),
    );
    let gen0 = Generation {
        media: Id(1),
        seek: Id(0),
        context: Id(1),
    };
    let gen_next_media = Generation {
        media: Id(2),
        seek: Id(0),
        context: Id(1),
    };
    let gen_next_context = Generation {
        media: Id(2),
        seek: Id(0),
        context: Id(2),
    };
    shared.open_window(Id(1), gen0).unwrap();

    let mut bridge = Bridge {
        queue_revision: Some(41),
        shared: shared.clone(),
        io: IoPool::new().unwrap(),
        generation: gen0,
        read: None,
        window: Some(Id(1)),
        request_scope: None,
    };
    let sync_op = bridge
        .submit(sample_http.clone(), &BTreeMap::new())
        .unwrap();
    bridge.on_event(gen0, None, Some(42));

    let resolve_cancel = HttpCancel::default();
    bridge.on_request(Some(EventRequest::Work(resolve_cancel.clone())));
    let _resolve_op = bridge
        .submit(sample_http.clone(), &BTreeMap::new())
        .unwrap();
    bridge.on_request(None);

    // Media-only advance preserves non-request-cancelled Control HTTP; explicit request_scope
    // (such as SourceResolve cancellation on media switch) still cancels immediately.
    shared.advance_window(Id(1), gen_next_media).unwrap();
    let (sync_ctx, sync_done) = {
        let mut list = captured.lock().unwrap();
        let resolve_entry = list.pop().unwrap();
        let sync_entry = list.pop().unwrap();
        assert!(!sync_entry.0.cancel.is_cancelled());
        resolve_cancel.cancel();
        assert!(resolve_entry.0.cancel.is_cancelled());
        (resolve_entry.1)(Err(ErrorCode::Cancelled));
        sync_entry
    };
    assert!(!sync_ctx.cancel.is_cancelled());
    sync_done(Ok(IoOutcome::new(serde_json::json!({"status":200}), None)));
    assert_eq!(
        shared.current_generation_for_scope(
            Some(Id(1)),
            gen0,
            crate::scope::EventScope::ContextScoped
        ),
        Some(gen_next_media)
    );

    // Drain Sweep, WindowOpened-not-present, and verify sync_op's context-scoped completion survived.
    let mut saw_sync_completion = false;
    for _ in 0..4 {
        match shared.next() {
            Some(Message::Completed {
                operation,
                window: Some(Id(1)),
                context_scoped: true,
                queue_revision: Some(41),
                result: Ok(_),
                ..
            }) if operation == sync_op => {
                saw_sync_completion = true;
                break;
            }
            Some(Message::Sweep | Message::Completed { .. }) => continue,
            other => panic!("unexpected message: {}", other.is_some()),
        }
    }
    assert!(saw_sync_completion);

    // Context advance cancels in-flight Control HTTP cleanly.
    bridge.on_event(gen_next_media, None, None);
    let _ctx_op = bridge.submit(sample_http, &BTreeMap::new()).unwrap();
    shared.advance_window(Id(1), gen_next_context).unwrap();
    let (ctx_ctx, ctx_done) = captured.lock().unwrap().pop().unwrap();
    assert!(ctx_ctx.cancel.is_cancelled());
    ctx_done(Err(ErrorCode::Cancelled));
    shared.stop();
}

#[test]
fn mailbox_next_holds_context_completion_until_advance_window_becomes_ready() {
    use iris_api::v2::task::Task;
    use std::sync::{Barrier, Mutex};

    struct BlockingWindowChange {
        captured: Arc<Mutex<Vec<Completion>>>,
        enter_change: Arc<Barrier>,
        release_change: Arc<Barrier>,
        arm_block: Arc<std::sync::atomic::AtomicBool>,
    }
    impl Executor for BlockingWindowChange {
        fn prepare(
            &self,
            _: Task,
            _: &BTreeMap<u64, Arc<Blob>>,
            _: TaskContext,
        ) -> Result<Operation, ErrorCode> {
            let captured = self.captured.clone();
            Ok(Operation::deferred(move |done| {
                captured.lock().unwrap().push(done);
                Ok(())
            }))
        }
        fn close(&self, _: u64) -> Result<(), ErrorCode> {
            Err(ErrorCode::StaleHandle)
        }
        fn stop(&self) {}
        fn window_changed(&self, _: Id, _: Option<Generation>) {
            if self
                .arm_block
                .swap(false, std::sync::atomic::Ordering::AcqRel)
            {
                self.enter_change.wait();
                self.release_change.wait();
            }
        }
    }

    let captured = Arc::new(Mutex::new(Vec::new()));
    let enter_change = Arc::new(Barrier::new(2));
    let release_change = Arc::new(Barrier::new(2));
    let arm_block = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let shared = Arc::new(
        Mailbox::new(
            "advance-race".into(),
            Role::Control,
            Generation::default(),
            BTreeSet::new(),
            Ledger::default(),
            Arc::new(BlockingWindowChange {
                captured: captured.clone(),
                enter_change: enter_change.clone(),
                release_change: release_change.clone(),
                arm_block: arm_block.clone(),
            }),
            Arc::new(|| {}),
        )
        .unwrap(),
    );
    let gen0 = Generation {
        media: Id(1),
        seek: Id(0),
        context: Id(1),
    };
    let gen_next_media = Generation {
        media: Id(2),
        seek: Id(0),
        context: Id(1),
    };
    shared.open_window(Id(1), gen0).unwrap();

    let mut bridge = Bridge {
        queue_revision: None,
        shared: shared.clone(),
        io: IoPool::new().unwrap(),
        generation: gen0,
        read: None,
        window: Some(Id(1)),
        request_scope: None,
    };
    let op = bridge
        .submit(
            Task::HttpStart {
                method: "GET".into(),
                url: "https://example.com/sync".into(),
                headers: Vec::new(),
                body_handle: None,
                stream_body: false,
                follow_redirects: false,
                timeout_ms: Some(5000),
                origin_grant: None,
            },
            &BTreeMap::new(),
        )
        .unwrap();
    let done = captured.lock().unwrap().pop().unwrap();

    // Pause advance_window inside executor.window_changed while scope.ready == false.
    arm_block.store(true, std::sync::atomic::Ordering::Release);
    let adv_shared = shared.clone();
    let adv_thread = std::thread::spawn(move || adv_shared.advance_window(Id(1), gen_next_media));
    enter_change.wait();

    // Complete the surviving Control HTTP task while scope.ready == false.
    done(Ok(IoOutcome::new(serde_json::json!({"status":200}), None)));
    assert_eq!(
        shared.current_generation_for_scope(
            Some(Id(1)),
            gen0,
            crate::scope::EventScope::ContextScoped
        ),
        None
    );
    // Sweep is delivered immediately, then actor must NOT dequeue the unready window's completion
    // until advance_window restores scope.ready == true.
    assert!(matches!(shared.next(), Some(Message::Sweep)));

    let next_shared = shared.clone();
    let consumer = std::thread::spawn(move || {
        let msg = next_shared.next();
        let ready_gen = next_shared.current_generation_for_scope(
            Some(Id(1)),
            gen0,
            crate::scope::EventScope::ContextScoped,
        );
        (msg, ready_gen)
    });

    // Also exercise a surviving message already dequeued just before advance.
    // A stale media-bound callback must not block on this handoff.
    assert_eq!(
        shared.callback_generation(Some(Id(1)), gen0, crate::scope::EventScope::MediaScoped),
        None
    );
    // Release advance_window; consumer should wake only after scope.ready is restored.
    release_change.wait();
    adv_thread.join().unwrap().unwrap();
    let (msg, ready_gen) = consumer.join().unwrap();
    assert_eq!(ready_gen, Some(gen_next_media));
    assert!(matches!(
        msg,
        Some(Message::Completed {
            operation,
            window: Some(Id(1)),
            context_scoped: true,
            result: Ok(_),
            ..
        }) if operation == op
    ));
    // next() has already returned a message. The actor and the Hub then race
    // between generation lookup and a seek in the same window.
    let after_seek = Generation {
        seek: Id(1),
        ..gen_next_media
    };
    arm_block.store(true, std::sync::atomic::Ordering::Release);
    let advancing = shared.clone();
    let change = std::thread::spawn(move || advancing.advance_window(Id(1), after_seek));
    enter_change.wait();
    let handoff = std::thread::spawn(move || release_change.wait());
    let selected =
        shared.callback_generation(Some(Id(1)), gen0, crate::scope::EventScope::ContextScoped);
    handoff.join().unwrap();
    change.join().unwrap().unwrap();
    assert_eq!(selected, Some(after_seek));
    shared.stop();
}

#[test]
fn context_and_media_scoped_events_survive_advances_per_unified_event_scope() {
    use iris_api::v2::HostEvent;

    let shared = Mailbox::new(
        "event-scope".into(),
        Role::Control,
        Generation::default(),
        BTreeSet::new(),
        Ledger::default(),
        Arc::new(Reject),
        Arc::new(|| {}),
    )
    .unwrap();
    let gen0 = Generation {
        media: Id(1),
        seek: Id(1),
        context: Id(1),
    };
    let gen_seek = Generation {
        media: Id(1),
        seek: Id(2),
        context: Id(1),
    };
    let gen_media = Generation {
        media: Id(2),
        seek: Id(0),
        context: Id(1),
    };
    let gen_ctx = Generation {
        media: Id(2),
        seek: Id(0),
        context: Id(2),
    };
    shared.open_window(Id(1), gen0).unwrap();

    let encode = |ev: &HostEvent<serde_json::Value>| serde_json::to_vec(ev).unwrap();
    let browse = encode(&HostEvent::SourceBrowse {
        request_id: Id(10),
        source_id: "src".into(),
        folder_id: None,
        page: None,
        query: None,
        filters: Default::default(),
    });
    let origin = encode(&HostEvent::OriginGranted {
        request_id: Id(11),
        origin: "https://example.com".into(),
        grant: Some(Id(99)),
        insecure_auth: false,
    });
    let cancel = encode(&HostEvent::RequestCancelled { request_id: Id(12) });
    let selection = encode(&HostEvent::SelectionGranted {
        selection: Id(13),
        media: Id(1),
        count: 1,
    });
    let tick = encode(&HostEvent::Tick {
        generation: gen0,
        position: 0.0,
        duration: 10.0,
        paused: false,
    });

    for ev in [&browse, &origin, &cancel, &selection, &tick] {
        shared.send_window(Id(1), gen0, ev.clone()).unwrap();
    }

    // Seek advance drops Tick (Exact) but keeps SelectionGranted (MediaScoped) and all ContextScoped events.
    shared.advance_window(Id(1), gen_seek).unwrap();
    assert!(matches!(shared.next(), Some(Message::Sweep)));
    let mut after_seek = Vec::new();
    for _ in 0..4 {
        let Some(Message::Event { scope, .. }) = shared.next() else {
            panic!("expected 4 surviving events after seek advance");
        };
        after_seek.push(scope);
    }
    assert_eq!(
        after_seek,
        vec![
            crate::scope::EventScope::ContextScoped,
            crate::scope::EventScope::ContextScoped,
            crate::scope::EventScope::ContextScoped,
            crate::scope::EventScope::MediaScoped,
        ]
    );

    // Media advance drops SelectionGranted (MediaScoped) but keeps Browse/OriginGranted/RequestCancelled.
    for ev in [&browse, &origin, &cancel, &selection] {
        shared.send_window(Id(1), gen_seek, ev.clone()).unwrap();
    }
    shared.advance_window(Id(1), gen_media).unwrap();
    assert!(matches!(shared.next(), Some(Message::Sweep)));
    for _ in 0..3 {
        let Some(Message::Event { scope, .. }) = shared.next() else {
            panic!("expected 3 ContextScoped events to survive media advance");
        };
        assert_eq!(scope, crate::scope::EventScope::ContextScoped);
    }

    // A user can dismiss the browse before deciding on the origin or
    // while its receipt is queued. Neither order revives the source.
    for before_enqueue in [true, false] {
        let token = HttpCancel::default();
        if before_enqueue {
            token.cancel();
        }
        shared
            .send_cancellable(Id(1), gen_media, origin.clone(), Some(token.clone()), false)
            .unwrap();
        if !before_enqueue {
            token.cancel();
        }
        let receipt = shared.next().unwrap();
        assert!(!receipt.delivery_cancelled());
        assert!(receipt.request_scope().unwrap().is_cancelled());
    }

    // Context advance drops ContextScoped events too.
    shared.send_window(Id(1), gen_media, browse).unwrap();
    shared.advance_window(Id(1), gen_ctx).unwrap();
    assert!(matches!(shared.next(), Some(Message::Sweep)));
    assert!(
        shared
            .current_generation_for_scope(
                Some(Id(1)),
                gen_media,
                crate::scope::EventScope::ContextScoped
            )
            .is_none()
    );
    shared.stop();
}

#[test]
fn component_claim_cancellation_and_late_results_have_one_terminal_state() {
    use crate::actor::component::{ComponentStatus, Phase, Purpose, Session};
    let shared = mailbox();
    let session = Arc::new(Session {
        id: Id(1),
        owner: "fixture".into(),
        digest: [0; 32],
        fields: BTreeMap::new(),
        wake: Arc::new(|| {}),
        delivery: Default::default(),
        _memory: shared
            .ledger
            .reserve("fixture", &[(Resource::Handle, 1)])
            .unwrap(),
    });
    let queued = session.turn(Purpose::Command).unwrap();
    assert!(queued.eligible());
    assert!(matches!(
        session.turn(Purpose::Command),
        Err(ErrorCode::Backpressure)
    ));
    session.lock().receipt.as_mut().unwrap().cancel();
    assert!(!queued.claim(&shared.cancel));
    assert_eq!(
        session.lock().receipt.take().unwrap().phase,
        Phase::Done(ComponentStatus::Cancelled)
    );
    let later = session.turn(Purpose::Command).unwrap();
    drop(queued);
    assert!(later.claim(&shared.cancel));
    assert!(!later.claim(&shared.cancel));
    {
        let mut state = session.lock();
        let r = state.receipt.as_mut().unwrap();
        r.cancel();
        assert_eq!(r.phase, Phase::Running);
        r.expire(r.deadline);
        assert_eq!(r.phase, Phase::Done(ComponentStatus::Unknown));
    }
    drop(later);
    assert_eq!(
        session.lock().receipt.take().unwrap().phase,
        Phase::Done(ComponentStatus::Unknown)
    );
    let abandoned = session.turn(Purpose::Command).unwrap();
    drop(abandoned);
    assert_eq!(
        session.lock().receipt.take().unwrap().phase,
        Phase::Done(ComponentStatus::Unavailable)
    );
}

fn component_fixture(
    fields: BTreeMap<String, iris_api::ComponentField>,
) -> (Mailbox, Arc<crate::actor::component::Session>) {
    use crate::actor::component::Session;
    let shared = Mailbox::new(
        "fixture".into(),
        Role::Control,
        Generation::default(),
        BTreeSet::from([
            Capability::Notifications,
            Capability::ControlPlayback,
            Capability::UiOverlay,
        ]),
        Ledger::default(),
        Arc::new(Reject),
        Arc::new(|| {}),
    )
    .unwrap();
    let session = Arc::new(Session {
        id: Id(2),
        owner: "fixture".into(),
        digest: [0; 32],
        fields,
        wake: Arc::new(|| {}),
        delivery: Default::default(),
        _memory: shared
            .ledger
            .reserve("fixture", &[(Resource::Handle, 1)])
            .unwrap(),
    });
    (shared, session)
}

#[test]
fn component_overlay_activation_survives_unmount_only_until_a_decision_or_projection() {
    use crate::actor::component::{Purpose, receive};
    use iris_api::{
        Color, ComponentField, OverlayNode,
        v2::{ComponentOutcome, ComponentRejection, ComponentValue, WireU64},
    };
    let (shared, session) =
        component_fixture(BTreeMap::from([("hud".into(), ComponentField::Bool)]));
    for accepted in [false, true] {
        let mut turn = session.turn(Purpose::Switch(true)).unwrap();
        turn.switch_field = Some("hud".into());
        assert!(!session.lock().awaiting_overlay());
        assert!(turn.claim(&shared.cancel));
        assert!(session.lock().awaiting_overlay());
        let mut reply = vec![HostCommand::ComponentResult {
            outcome: if accepted {
                ComponentOutcome::Applied
            } else {
                ComponentOutcome::Rejected {
                    reason: ComponentRejection::Denied,
                }
            },
        }];
        if accepted {
            reply.push(HostCommand::ComponentState {
                use_id: session.id,
                revision: WireU64(1),
                values: BTreeMap::from([("hud".into(), ComponentValue::Bool(true))]),
            });
            reply.push(HostCommand::SetOverlay {
                nodes: vec![OverlayNode::Line {
                    x1: 0.1,
                    y1: 0.1,
                    x2: 0.9,
                    y2: 0.9,
                    color: Color::Accent,
                    width: 1.5,
                    opacity: 0.8,
                }],
            });
        }
        receive(
            &shared,
            Id(7),
            Generation::default(),
            &session,
            Some(&turn),
            &mut reply,
            None,
        )
        .unwrap();
        drop(turn);
        let mut delivery = session.lock();
        assert_eq!(delivery.awaiting_overlay(), accepted);
        assert_eq!(delivery.overlay_requested, accepted);
        delivery.receipt.take();
        assert_eq!(delivery.awaiting_overlay(), accepted);
        delivery.slots.clear();
        assert!(!delivery.awaiting_overlay());
    }
}

#[test]
fn component_snapshots_commit_atomically_and_never_authorize_extra_effects() {
    use crate::actor::component::{ComponentStatus, Phase, Purpose, receive};
    use iris_api::{
        ComponentField,
        v2::{ComponentOutcome, ComponentRejection, ComponentValue, WireU64},
    };
    let (shared, session) = component_fixture(BTreeMap::from([(
        "duration".to_owned(),
        ComponentField::DurationMs,
    )]));
    let snapshot = |rev, value| HostCommand::ComponentState {
        use_id: Id(2),
        revision: WireU64(rev),
        values: BTreeMap::from([(
            "duration".into(),
            ComponentValue::DurationMs(WireU64(value)),
        )]),
    };
    let send = |turn: Option<&crate::actor::component::Turn>, mut batch: Vec<HostCommand>| {
        receive(
            &shared,
            Id(7),
            Generation::default(),
            &session,
            turn,
            &mut batch,
            None,
        )
    };
    let applied = HostCommand::ComponentResult {
        outcome: ComponentOutcome::Applied,
    };
    send(None, vec![snapshot(102, 900)]).unwrap();
    let operation = session.turn(Purpose::Command).unwrap();
    assert!(operation.claim(&shared.cancel));
    send(Some(&operation), vec![applied.clone(), snapshot(103, 0)]).unwrap();
    send(None, vec![snapshot(104, 1)]).unwrap();
    send(None, vec![snapshot(103, 0)]).unwrap();
    send(None, vec![snapshot(102, 900)]).unwrap();
    assert_eq!(session.lock().revision, 104);
    assert_eq!(
        session.lock().values["duration"],
        ComponentValue::DurationMs(WireU64(1))
    );
    assert_eq!(
        session.lock().receipt.take().unwrap().phase,
        Phase::Done(ComponentStatus::Confirmed(ComponentOutcome::Applied))
    );
    drop(operation);
    assert_eq!(send(None, vec![applied.clone()]), Err(ErrorCode::Denied));
    let mut wrong = snapshot(105, 2);
    if let HostCommand::ComponentState { use_id, .. } = &mut wrong {
        *use_id = Id(42);
    }
    for extra in [
        wrong,
        snapshot(105, 2),
        applied.clone(),
        HostCommand::SetSpeed { speed: 1.5 },
        HostCommand::CopyToClipboard {
            text: "never".into(),
        },
    ] {
        let turn = session.turn(Purpose::Command).unwrap();
        assert!(turn.claim(&shared.cancel));
        assert_eq!(
            send(Some(&turn), vec![applied.clone(), snapshot(105, 2), extra]),
            Err(ErrorCode::Denied)
        );
        drop(turn);
        assert_eq!(
            session.lock().receipt.take().unwrap().phase,
            Phase::Done(ComponentStatus::Unknown)
        );
        assert_eq!(session.lock().revision, 104);
    }
    for incomplete in [
        vec![],
        vec![applied.clone()],
        vec![applied.clone(), snapshot(104, 9)],
    ] {
        let turn = session.turn(Purpose::Command).unwrap();
        assert!(turn.claim(&shared.cancel));
        send(Some(&turn), incomplete).unwrap();
        assert_eq!(
            session.lock().receipt.take().unwrap().phase,
            Phase::Done(ComponentStatus::Unknown)
        );
        assert_eq!(session.lock().revision, 104);
    }
    // A timed-out observer cannot turn the late projection into a success signal.
    let expired = session.turn(Purpose::Command).unwrap();
    assert!(expired.claim(&shared.cancel));
    {
        let mut delivery = session.lock();
        let receipt = delivery.receipt.as_mut().unwrap();
        receipt.expire(receipt.deadline);
    }
    send(Some(&expired), vec![applied.clone(), snapshot(105, 42)]).unwrap();
    assert_eq!(
        session.lock().receipt.take().unwrap().phase,
        Phase::Done(ComponentStatus::Unknown)
    );
    assert_eq!(session.lock().revision, 105);
    let mut replay = vec![
        snapshot(105, 42),
        HostCommand::SetStatuses { badges: Vec::new() },
        HostCommand::SetOverlay { nodes: vec![] },
        HostCommand::SetSpeed { speed: 1.5 },
    ];
    crate::actor::component::discard_projection(&mut replay);
    assert!(matches!(replay.as_slice(), [HostCommand::SetSpeed { .. }]));
    let rejection = ComponentOutcome::Rejected {
        reason: ComponentRejection::Conflict,
    };
    let turn = session.turn(Purpose::Command).unwrap();
    assert!(turn.claim(&shared.cancel));
    send(
        Some(&turn),
        vec![HostCommand::ComponentResult { outcome: rejection }],
    )
    .unwrap();
    assert_eq!(
        session.lock().receipt.take().unwrap().phase,
        Phase::Done(ComponentStatus::Confirmed(rejection))
    );
}
