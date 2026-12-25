use super::*;
use std::time::Instant;

#[test]
fn completed_reads_release_delivery_state_without_a_seek() {
    let shared = mailbox();
    for n in 0..2000 {
        let ticket = shared.read("resource".into(), n, 1, None).unwrap();
        let id = Id(ticket.request);
        let event = shared.next().unwrap();
        assert!(matches!(event, Message::Event { read: Some(read), .. } if read == id));
        assert!(shared.deliver_read(id));
        drop(event);
        if n % 2 == 0 {
            shared.reply(id.0, blob(&shared, b"x"), false).unwrap();
            let result = ticket.receive(Duration::from_secs(1)).unwrap();
            assert_eq!(result.blob.bytes, b"x");
        } else {
            shared.fail(id.0, ErrorCode::IoError).unwrap();
            assert!(matches!(
                ticket.receive(Duration::from_secs(1)),
                Err(ErrorCode::IoError)
            ));
        }
        assert!(!shared.has_read(id));
        assert!(
            !shared.deliver_read(id),
            "terminal requests must retain no delivery record"
        );
        drop(ticket);
        assert_eq!(shared.ledger.used(None, Resource::StreamRead), 0);
        assert_eq!(shared.ledger.used(None, Resource::HostBytes), 0);
    }
    // Dropping completed tickets must not enqueue cancellation notifications.
    shared.send(b"{}".to_vec(), None).unwrap();
    assert!(matches!(
        shared.next(),
        Some(Message::Event { read: None, .. })
    ));
    shared.stop();
}

#[test]
fn cancellation_remembers_delivery_only_for_its_own_live_request() {
    for delivered in [false, true] {
        let shared = mailbox();
        let ticket = shared.read("resource".into(), 0, 1, None).unwrap();
        let id = Id(ticket.request);
        drop(shared.next().unwrap());
        if delivered {
            assert!(shared.deliver_read(id));
        }
        drop(ticket);
        assert!(!shared.deliver_read(id));
        let notice = shared.next().unwrap();
        assert!(matches!(&notice, Message::Cancelled { request, read }
            if *request == id && read.delivered == delivered));
        // Cancellation delivery continues to own its bounded read slot.
        assert_eq!(shared.ledger.used(None, Resource::StreamRead), 1);
        drop(notice);
        assert_eq!(shared.ledger.used(None, Resource::StreamRead), 0);
        assert_eq!(shared.ledger.used(None, Resource::HostBytes), 0);
        shared.stop();
    }
}

#[test]
fn seek_releases_delivered_reads_and_does_not_mark_the_next_request() {
    let shared = mailbox();
    let old = shared.read("resource".into(), 0, 1, None).unwrap();
    drop(shared.next().unwrap());
    assert!(shared.deliver_read(Id(old.request)));
    shared
        .advance(Generation {
            seek: Id(1),
            ..Generation::default()
        })
        .unwrap();
    assert!(matches!(
        old.receive(Duration::from_secs(1)),
        Err(ErrorCode::Cancelled)
    ));
    assert!(!shared.deliver_read(Id(old.request)));
    assert!(matches!(shared.next(), Some(Message::Sweep)));
    let next = shared.read("resource".into(), 0, 1, None).unwrap();
    drop(shared.next().unwrap());
    drop(next);
    assert!(matches!(shared.next(), Some(Message::Cancelled { read, .. }) if !read.delivered));
    assert_eq!(shared.ledger.used(None, Resource::HostBytes), 0);
    shared.stop();
}

#[test]
fn receive_cancellable_wakes_immediately_on_http_cancel() {
    let shared = mailbox();
    let ticket = shared.read("resource".into(), 0, 1, None).unwrap();
    let cancel = HttpCancel::default();
    let worker_cancel = cancel.clone();
    let starter = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(20));
        worker_cancel.cancel();
    });
    let started = Instant::now();
    assert!(matches!(
        ticket.receive_cancellable(&cancel, Duration::from_secs(10)),
        Err(ErrorCode::Cancelled)
    ));
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "receive_cancellable must wake via Condvar callback rather than waiting on timeout"
    );
    starter.join().unwrap();
    drop(ticket);
    shared.stop();
}

#[test]
fn read_lease_drop_releases_ledger_reservation_before_slot_counter() {
    let shared = mailbox();
    // Pre-reserve 4 of 8 per-plugin StreamRead units in the Ledger and hold 3 mailbox
    // read slots, so the 4th mailbox read sits at BOTH the 4-slot mailbox cap AND the
    // 8-unit Ledger cap. Any slot release before Ledger release would hit QuotaExceeded.
    let _pinned = shared
        .ledger
        .reserve(&shared.owner, &[(Resource::StreamRead, 4)])
        .unwrap();
    let mut held = Vec::new();
    for i in 0..3 {
        let ticket = shared.read("resource".into(), i, 1, None).unwrap();
        drop(shared.next().unwrap());
        held.push(ticket);
    }
    let barrier = Arc::new(std::sync::Barrier::new(2));
    for round in 0..200u64 {
        let ticket = shared
            .read("resource".into(), 100 + round, 1, None)
            .unwrap();
        let req_id = ticket.request;
        drop(shared.next().unwrap());
        let b = barrier.clone();
        let m = shared.clone();
        let releaser = std::thread::spawn(move || {
            b.wait();
            m.fail(req_id, ErrorCode::IoError).unwrap();
            drop(ticket);
        });
        barrier.wait();
        while shared.active_read_slots() == 4 {
            std::hint::spin_loop();
        }
        let reacquired = shared
            .read("resource".into(), 1000 + round, 1, None)
            .expect("once ReadLease decrements slot counter, Ledger StreamRead must already be released");
        releaser.join().unwrap();
        drop(shared.next().unwrap());
        shared.fail(reacquired.request, ErrorCode::IoError).unwrap();
        drop(reacquired);
    }
    for ticket in held {
        shared.fail(ticket.request, ErrorCode::IoError).unwrap();
        drop(ticket);
    }
    drop(_pinned);
    assert_eq!(shared.ledger.used(None, Resource::StreamRead), 0);
    assert_eq!(shared.ledger.used(None, Resource::HostBytes), 0);
    shared.stop();
}

#[test]
fn cancelled_in_flight_reply_does_not_abort_the_replacement_read() {
    let stale = ErrorCode::StaleHandle as i32;
    let error = serde_json::json!({"error":{"code":stale,"message":""}}).to_string();
    let wasm = wat::parse_str(format!(
        r#"(module
        (import "iris_v2" "host_close" (func $close (param i64) (result i32)))
        (import "iris_v2" "host_blob_new" (func $blob (param i32 i32) (result i64)))
        (import "iris_v2" "host_stream_reply" (func $reply (param i64 i64 i32) (result i64)))
        (memory (export "memory") 4 8)
        (data (i32.const 1024) "{error_bytes}")
        (data (i32.const 3000) "x")
        (func (export "iris_abi_version") (result i32) i32.const 2)
        (func (export "iris_alloc") (param i32) (result i32) i32.const 32768)
        (func (export "iris_dealloc") (param i32 i32))
        (global $old (mut i64) (i64.const 0))
        (func (export "iris_on_event") (param $p i32) (param i32) (result i64)
            (local $id i64) (local $digit i32)
            (loop $scan
                (if (i64.ne (i64.load align=1 (local.get $p)) (i64.const {needle}))
                    (then (local.set $p (i32.add (local.get $p) (i32.const 1))) (br $scan))))
            (local.set $p (i32.add (local.get $p) (i32.const {prefix_len})))
            (block $done (loop $digits
                (local.set $digit (i32.sub (i32.load8_u (local.get $p)) (i32.const 48)))
                (br_if $done (i32.gt_u (local.get $digit) (i32.const 9)))
                (local.set $id (i64.add (i64.mul (local.get $id) (i64.const 10))
                    (i64.extend_i32_u (local.get $digit))))
                (local.set $p (i32.add (local.get $p) (i32.const 1))) (br $digits)))
            (if (i64.eqz (global.get $old)) (then
                (global.set $old (local.get $id))
                (drop (call $close (i64.const 1)))
                (if (i64.ne (call $reply (local.get $id) (call $blob (i32.const 3000) (i32.const 1))
                    (i32.const 0)) (i64.const {stale})) (then unreachable))
                (return (i64.const {packed_error}))))
            ;; Ignore the cancellation notification for the old request.
            (if (i64.ne (local.get $id) (global.get $old)) (then
                (drop (call $reply (local.get $id) (call $blob (i32.const 3000) (i32.const 1))
                    (i32.const 0)))))
            (i64.const 0)))"#,
        needle = i64::from_le_bytes(*b"request_"),
        prefix_len = r#"request_id":""#.len(),
        error_bytes = error.replace('"', "\\22"),
        packed_error = iris_api::v2::pack(1024, error.len() as u32),
    ))
    .unwrap();
    let engine = RuntimeEngine::new().unwrap();
    let module = engine
        .compile(&wasm, &iris_base::rt::CancelToken::new())
        .unwrap();
    let actor = Actor::spawn(Spawn {
        engine,
        module,
        role: Role::Stream,
        owner: "fixture".into(),
        grants: BTreeSet::new(),
        ledger: Ledger::default(),
        io: IoPool::new().unwrap(),
        executor: Arc::new(Reject),
        generation: Generation::default(),
        wake: Arc::new(|| {}),
    })
    .unwrap();
    // The first guest callback closes this operation synchronously, dropping
    // the ticket strictly after delivery and before host_stream_reply.
    let cancel = HttpCancel::default();
    let old = Arc::new(Mutex::new(None::<ReadTicket>));
    let ticket = old.clone();
    let _registration = cancel
        .register_callback(Arc::new(move || {
            drop(ticket.lock().unwrap().take());
        }))
        .unwrap();
    actor.shared.operations.lock().unwrap().insert(
        1,
        PendingOperation {
            cancel: cancel.clone(),
            window: None,
        },
    );
    let mut slot = old.lock().unwrap();
    *slot = Some(actor.read("resource".into(), 0, 1, None).unwrap());
    let replacement = actor.read("resource".into(), 80, 1, None).unwrap();
    drop(slot);
    let result = replacement.receive(Duration::from_secs(4)).unwrap();
    assert!(cancel.is_cancelled());
    assert!(old.lock().unwrap().is_none());
    assert_eq!(result.blob.bytes, b"x");
    actor.stop();
}
