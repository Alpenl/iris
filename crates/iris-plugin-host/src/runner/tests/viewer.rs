//! Synthetic input only. No independent challenge format is chosen here.
use super::*;
use crate::catalog::viewers::{Directory, Input, Offer};
use iris_api::v2::pack;
use iris_core::resource::{ReadError, ResourceId};
use std::sync::atomic::AtomicUsize;

const DECLARATION: &[u8] = br#"{
    "id":"demo.notifications","name":"Local reader","version":"0.0.1","api_version":"0.0.10",
    "protocol":2,"abi":2,"entry":"plugin.wasm","permissions":["read_selected_resource"],
    "viewer":{"experiment":1,"extensions":[],"magic_hex":"66697273740a"}
}"#;
const ITEM: ResourceId = ResourceId {
    profile: 1,
    account: 0,
    source: 3,
    object: 4,
    revision: 5,
    representation: 0,
};
const BYTES: &[u8] = b"first\nsecond";
const DISPLAY: &str = r#"{"kind":"display","title":"Selection","text":"second","locator":"line-2","previous":"line-1","next":null}"#;
const READ: &str = r#"{"kind":"read","offset":"6","len":6}"#;

fn escaped(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for byte in bytes {
        write!(out, "\\{byte:02x}").unwrap();
    }
    out
}

/// Echo the current request ID from the actual wire event. Only the second
/// event may supply the requested second slice. Both blocks share one store.
fn module(result: &str, before_close: &str, after_close: &str) -> Vec<u8> {
    let prefix = br#"{"ok":[{"command":"viewer_result","request_id":""#;
    let suffix = |value: &str| format!(r#"","result":{value}}}]}}"#);
    let first = suffix(result);
    let second = suffix(DISPLAY);
    let head = prefix.len();
    let first_len = first.len();
    let next_len = second.len();
    let shift = pack(128, 0);
    wat::parse_str(format!(r#"(module
      (import "iris_v2" "host_blob_len" (func $len (param i64)(result i64)))
      (import "iris_v2" "host_blob_read" (func $read (param i64 i64 i32 i32)(result i64)))
      (import "iris_v2" "host_close" (func $close (param i64)(result i32)))
      (memory (export "memory") 19)
      (data (i32.const 128) "{prefix}")
      (data (i32.const 1024) "{first}")
      (data (i32.const 2048) "{second}")
      (global $turn (mut i32) (i32.const 0))
      (global $old (mut i64) (i64.const 0))
      (func (export "iris_abi_version") (result i32) i32.const 2)
      (func (export "iris_alloc") (param i32) (result i32) i32.const 4096)
      (func (export "iris_dealloc") (param i32 i32))
      (func $find (param $ptr i32)(param $tag i32)(param $skip i32)(result i32)
        (loop $scan
          local.get $ptr i32.load local.get $tag i32.eq
          if local.get $ptr local.get $skip i32.add return end
          local.get $ptr i32.const 1 i32.add local.set $ptr br $scan) unreachable)
      (func (export "iris_on_event") (param $event i32)(param i32)(result i64)
        (local $id i64)(local $ptr i32)(local $n i32)(local $digits i32)
        local.get $event i32.const 0x626f6c62 i32.const 7 call $find local.set $ptr
        (block $end (loop $number
          local.get $ptr i32.load8_u i32.const 34 i32.eq br_if $end
          local.get $id i64.const 10 i64.mul
          local.get $ptr i64.load8_u i64.const 48 i64.sub i64.add local.set $id
          local.get $ptr i32.const 1 i32.add local.set $ptr br $number))
        local.get $id call $len i32.wrap_i64 local.set $n
        local.get $id i64.const 0 i32.const 131072 local.get $n call $read
        local.get $n i64.extend_i32_u i64.ne if unreachable end
        i32.const 131072 i32.load8_u
        global.get $turn if (result i32) i32.const 115 else i32.const 102 end
        i32.ne if unreachable end
        {before_close}
        local.get $id call $close if unreachable end
        {after_close}
        local.get $id global.set $old
        local.get $event i32.const 0x75716572 i32.const 13 call $find local.set $ptr
        (block $done (loop $copy
          local.get $ptr i32.load8_u i32.const 34 i32.eq br_if $done
          i32.const 128 i32.const {head} i32.add local.get $digits i32.add
          local.get $ptr i32.load8_u i32.store8
          local.get $digits i32.const 1 i32.add local.set $digits
          local.get $ptr i32.const 1 i32.add local.set $ptr br $copy))
        global.get $turn if (result i32) i32.const {next_len} else i32.const {first_len} end local.set $n
        i32.const 128 i32.const {head} i32.add local.get $digits i32.add
        global.get $turn if (result i32) i32.const 2048 else i32.const 1024 end
        local.get $n memory.copy
        i32.const 1 global.set $turn
        i64.const {shift} local.get $n i32.const {head} i32.add local.get $digits i32.add i64.extend_i32_u i64.or))"#,
        prefix=escaped(prefix),first=escaped(first.as_bytes()),second=escaped(second.as_bytes())
    )).unwrap()
}

struct View {
    f: Fixture,
    directory: Directory,
    input: Input,
    offer: Offer,
    binding: Binding,
    session: Session,
}

impl View {
    fn new(module: Vec<u8>) -> Self {
        let f = Fixture::with_manifest(module, DECLARATION);
        let directory = Directory::new(WINDOW, [ITEM]).unwrap();
        let input = directory
            .open(ITEM, BYTES.len() as u64, Instant::now() + MAX_TIME)
            .unwrap();
        let mut offers = input.offers(&f.index);
        assert_eq!(offers.len(), 1);
        let offer = offers.remove(0);
        assert!(offer.surface().is_none() && offer.viewer().is_some());
        let mut session = Session::enabled(f.owner.clone(), WINDOW);
        session
            .grant(&f.index, Requester::User, offer.access(), input.expires())
            .unwrap();
        let binding = session.bind(&f.index, offer.access()).unwrap();
        Self {
            f,
            directory,
            input,
            offer,
            binding,
            session,
        }
    }
    fn send(
        &mut self,
        runner: &mut Runner,
        read: impl FnMut(u64, usize) -> Result<Vec<u8>, ReadError> + Send + 'static,
    ) -> Result<Pending, ErrorCode> {
        runner.submit_viewer(
            &self.f.index,
            &mut self.session,
            self.f.installation.clone(),
            ViewerRequest {
                input: &self.input,
                offer: &self.offer,
                binding: &self.binding,
                extension: None,
                locator: None,
                read,
            },
        )
    }
    fn finish(&mut self, ready: Ready) -> Result<ViewerResult, ErrorCode> {
        ready.finish_viewer(
            &self.f.index,
            &mut self.session,
            &self.f.installation.1,
            &self.offer,
            &self.input,
        )
    }
}

fn bytes(offset: u64, len: usize) -> Result<Vec<u8>, ReadError> {
    Ok(BYTES[offset as usize..offset as usize + len].to_vec())
}

#[test]
fn a_revoked_viewer_receipt_never_starts_the_consumers_local_verification() {
    let mut view = View::new(module(READ, "", ""));
    let mut runner = Runner::default();
    let pending = view.send(&mut runner, bytes).unwrap();
    let read = pending.cancel_token().child().unwrap();
    let released = receive_after(pending, || {
        view.directory.revoke();
        eventually(|| runner.lanes.iter().all(Lane::finished));
    });
    assert!(read.is_cancelled());
    assert!(matches!(released, Err(ErrorCode::Cancelled)));
    runner.shutdown().unwrap();
}

#[test]
fn cancelled_reader_keeps_its_slot_until_the_actual_read_returns() {
    use std::sync::mpsc::sync_channel;
    let mut view = View::new(module(READ, "", ""));
    let mut runner = Runner::default();
    let (entered, first) = sync_channel(1);
    let (release, exit) = sync_channel(1);
    let source = CancelToken::new();
    let reader = source.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let pending = view
        .send(&mut runner, move |offset, len| {
            count.fetch_add(1, Ordering::Relaxed);
            entered.try_send(()).unwrap();
            exit.recv_timeout(MAX_TIME).unwrap();
            assert!(reader.is_cancelled());
            bytes(offset, len)
        })
        .unwrap();
    pending.cancel_token().link(&source).unwrap();
    first.recv_timeout(MAX_TIME).unwrap();
    view.directory.revoke();
    assert!(matches!(
        receive_after(pending, || {}),
        Err(ErrorCode::Cancelled)
    ));
    assert!(source.is_cancelled());
    assert!(!runner.lanes[0].finished());
    release.send(()).unwrap();
    eventually(|| runner.lanes[0].finished());
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    runner.shutdown().unwrap();
}

#[test]
fn displayed_pages_do_not_hold_all_workers_until_the_normal_idle_timeout() {
    let mut runner = Runner::default();
    let mut displayed = Vec::new();
    for _ in 0..=LANES {
        let mut view = View::new(module(READ, "", ""));
        let ready = wait(view.send(&mut runner, bytes).unwrap()).unwrap();
        assert!(matches!(
            view.finish(ready),
            Ok(ViewerResult::Display { .. })
        ));
        eventually(|| runner.lanes.iter().all(Lane::finished));
        assert!(
            view.session
                .holds(&view.f.index, view.offer.access(), &view.binding)
        );
        displayed.push(view);
    }
    assert!(displayed.iter().all(|view| view.input.current()));
    runner.shutdown().unwrap();
}

#[test]
fn signed_read_requests_use_only_the_current_item_and_grant_once() {
    let mut view = View::new(module(READ, "", ""));
    let mut runner = Runner::default();
    let reads = Arc::new(Mutex::new(Vec::new()));
    let seen = reads.clone();
    let pending = view
        .send(&mut runner, move |offset, len| {
            seen.lock().unwrap().push((offset, len));
            bytes(offset, len)
        })
        .unwrap();
    assert!(view.send(&mut runner, bytes).is_err());
    let result = view.finish(wait(pending).unwrap()).unwrap();
    assert!(
        matches!(result, ViewerResult::Display { ref text, ref locator, .. }
            if text == "second" && locator == "line-2")
    );
    assert_eq!(*reads.lock().unwrap(), [(0, 12), (6, 6)]);
    assert!(view.send(&mut runner, bytes).is_err());
    runner.shutdown().unwrap();
}

#[test]
fn stale_blob_closed_blob_and_wrong_request_never_reach_the_display() {
    let wrong_id = br#"{"ok":[{"command":"viewer_result","request_id":"0","result":{"kind":"display","title":"x","text":"y","locator":"x"}}]}"#;
    let alias = "local.get $id i64.const 0 i32.const 4096 i32.const 1 call $read drop";
    let duplicate = "local.get $id i64.const 0 i32.const 131072 i32.const 1 call $read drop";
    for module in [
        module(
            READ,
            "global.get $turn if global.get $old call $len drop end",
            "",
        ),
        module(DISPLAY, "", "local.get $id call $len drop"),
        module(DISPLAY, alias, ""),
        module(DISPLAY, duplicate, ""),
        test_module(wrong_id),
        test_module(TOAST),
    ] {
        let mut view = View::new(module);
        let mut runner = Runner::default();
        let pending = view.send(&mut runner, bytes).unwrap();
        assert!(wait(pending).and_then(|ready| view.finish(ready)).is_err());
        runner.shutdown().unwrap();
    }
}

#[test]
fn unavailable_or_revoked_input_never_reaches_the_guest() {
    let mut view = View::new(module(DISPLAY, "", ""));
    let mut runner = Runner::default();
    let count = Arc::new(AtomicUsize::new(0));
    let calls = count.clone();
    view.directory.revoke();
    assert!(
        view.send(&mut runner, move |offset, len| {
            calls.fetch_add(1, Ordering::Relaxed);
            bytes(offset, len)
        })
        .is_err()
    );
    assert_eq!(count.load(Ordering::Relaxed), 0);
    assert!(!view.session.is_active());
    let mut view = View::new(module(DISPLAY, "", ""));
    let pending = view.send(&mut runner, bytes).unwrap();
    let ready = wait(pending).unwrap();
    view.f.installation.2.revoke_version(ID, "0.0.1");
    assert!(view.finish(ready).is_err());
    runner.shutdown().unwrap();
}

#[test]
fn an_unapproved_window_foreign_install_or_legacy_command_cannot_read() {
    let mut view = View::new(module(DISPLAY, "", ""));
    let mut runner = Runner::default();
    let legacy = Fixture::install(test_module(TOAST));
    assert!(view.input.offers(&legacy.index).is_empty());
    assert!(
        Invocation::begin(
            &mut view.session,
            &view.f.index,
            (&view.f.owner, "show"),
            &view.binding,
            WINDOW,
            view.offer.access(),
            view.input.expires()
        )
        .is_err()
    );
    let original = view.f.installation.clone();
    let other = Fixture::with_manifest(module(DISPLAY, "", ""), DECLARATION);
    view.f.installation = other.installation.clone();
    assert!(
        view.send(&mut runner, |_, _| panic!("foreign release"))
            .is_err()
    );
    view.f.installation = original;
    view.session = Session::enabled(view.f.owner.clone(), SIBLING);
    assert!(
        view.send(&mut runner, |_, _| panic!("unapproved session"))
            .is_err()
    );
    let access = view.offer.access();
    let expires = view.input.expires();
    assert!(
        view.session
            .grant(&view.f.index, Requester::Page, access, expires)
            .is_err()
    );
    let delegated = Access::local(
        Capability::ReadSelectedResource,
        Requester::Plugin(1),
        1,
        ITEM.revision,
    )
    .with_source(ITEM.source, ITEM.account);
    assert!(
        view.session
            .grant(&view.f.index, Requester::User, delegated, expires)
            .is_err()
    );
    view.session
        .grant(&view.f.index, Requester::User, access, expires)
        .unwrap();
    view.binding = view.session.bind(&view.f.index, access).unwrap();
    assert!(
        view.send(&mut runner, |_, _| panic!("other window"))
            .is_err()
    );
    assert!(runner.lanes.is_empty());
    runner.shutdown().unwrap();
}

#[test]
fn cancelled_or_uninstalled_during_a_read_never_receives_another_block() {
    for uninstall in [false, true] {
        let mut view = View::new(module(READ, "", ""));
        let mut runner = Runner::default();
        let token = view.input.token().clone();
        let (store, selected, _) = view.f.installation.clone();
        let count = Arc::new(AtomicUsize::new(0));
        let calls = count.clone();
        let pending = view
            .send(&mut runner, move |offset, len| {
                calls.fetch_add(1, Ordering::Relaxed);
                if uninstall {
                    store.uninstall(&selected).unwrap();
                } else {
                    token.cancel();
                }
                bytes(offset, len)
            })
            .unwrap();
        assert!(wait(pending).and_then(|ready| view.finish(ready)).is_err());
        runner.shutdown().unwrap();
        assert_eq!(count.load(Ordering::Relaxed), 1);
    }
}

#[test]
fn neither_a_late_receipt_nor_the_public_command_path_can_present_a_viewer() {
    for change in 0..4 {
        let mut view = View::new(module(DISPLAY, "", ""));
        let mut runner = Runner::default();
        let pending = view.send(&mut runner, bytes).unwrap();
        let ready = wait(pending).unwrap();
        match change {
            0 => view.session.reload(SIBLING),
            1 => view.session.revoke(Capability::ReadSelectedResource),
            2 => {
                let replacement = view
                    .directory
                    .open(ITEM, BYTES.len() as u64, view.input.expires())
                    .unwrap();
                view.input = replacement;
                view.offer = view.input.offers(&view.f.index).remove(0);
            }
            _ => {
                assert_eq!(
                    ready.finish(
                        &view.f.index,
                        &mut view.session,
                        &view.f.installation.1,
                        WINDOW,
                        view.offer.access(),
                        |_| ()
                    ),
                    Err(ErrorCode::Denied)
                );
                runner.shutdown().unwrap();
                continue;
            }
        }
        assert!(view.finish(ready).is_err());
        runner.shutdown().unwrap();
    }
}

#[test]
fn mismatched_prefix_stops_before_guest_start_even_without_a_suffix() {
    let mut view = View::new(test_module(TOAST));
    let mut runner = Runner::default();
    let pending = view.send(&mut runner, |_, len| Ok(vec![0; len])).unwrap();
    assert_eq!(
        view.finish(wait(pending).unwrap()),
        Err(ErrorCode::Unsupported)
    );
    runner.shutdown().unwrap();
}

#[test]
fn cancelled_viewer_input_during_link_restores_dormant_session_without_faulting() {
    let mut view = View::new(test_module(TOAST));
    assert!(!view.session.is_active());

    // Simulate the race where Input is cancelled after Session::begin starts a worker
    // from State::Dormant, causing link_viewer_input to fail before any Lane is assigned.
    let call = view
        .session
        .begin(
            &view.f.index,
            &view.binding,
            WINDOW,
            view.offer.access(),
            view.input.expires(),
        )
        .unwrap();
    assert!(view.session.is_active());
    view.directory.revoke();
    assert_eq!(
        crate::runner::viewer::link_viewer_input(&mut view.session, view.input.token(), &call),
        Err(ErrorCode::Cancelled)
    );
    assert!(
        !view.session.is_active(),
        "failed unassigned viewer link must roll session back to State::Dormant"
    );

    // Calling expire() afterwards must NOT transition the session to State::Faulted:
    // a subsequent grant & begin on the same session must still succeed cleanly.
    view.session.expire();
    let fresh_dir = Directory::new(WINDOW, [ITEM]).unwrap();
    let fresh_input = fresh_dir
        .open(ITEM, BYTES.len() as u64, Instant::now() + MAX_TIME)
        .unwrap();
    let fresh_offer = fresh_input.offers(&view.f.index).remove(0);
    view.session
        .grant(
            &view.f.index,
            Requester::User,
            fresh_offer.access(),
            fresh_input.expires(),
        )
        .unwrap();
    let fresh_binding = view
        .session
        .bind(&view.f.index, fresh_offer.access())
        .unwrap();
    let live_call = view
        .session
        .begin(
            &view.f.index,
            &fresh_binding,
            WINDOW,
            fresh_offer.access(),
            fresh_input.expires(),
        )
        .unwrap();
    assert!(view.session.is_active());

    // Control A: after live_call completes (pending empty, worker still Running),
    // a subsequent viewer call has starts_worker == false; failing link_viewer_input
    // must cancel only that call and must NOT roll the running worker back to Dormant.
    view.session
        .execute(
            &view.f.index,
            &live_call,
            WINDOW,
            fresh_offer.access(),
            || (),
        )
        .unwrap();
    let second_dir = Directory::new(WINDOW, [ITEM]).unwrap();
    let second_input = second_dir
        .open(ITEM, BYTES.len() as u64, Instant::now() + MAX_TIME)
        .unwrap();
    let second_offer = second_input.offers(&view.f.index).remove(0);
    view.session
        .grant(
            &view.f.index,
            Requester::User,
            second_offer.access(),
            second_input.expires(),
        )
        .unwrap();
    let second_binding = view
        .session
        .bind(&view.f.index, second_offer.access())
        .unwrap();
    let second_call = view
        .session
        .begin(
            &view.f.index,
            &second_binding,
            WINDOW,
            second_offer.access(),
            second_input.expires(),
        )
        .unwrap();
    second_dir.revoke();
    assert_eq!(
        crate::runner::viewer::link_viewer_input(
            &mut view.session,
            second_input.token(),
            &second_call,
        ),
        Err(ErrorCode::Cancelled)
    );
    assert!(second_call.cancel_token().is_cancelled());
    assert!(view.session.is_active());
    assert!(!live_call.worker().is_cancelled());

    // Control B: when another call on a distinct capability is actively in-flight
    // (starts_worker == false, pending non-empty), failing link_viewer_input cancels
    // only the viewer call and preserves both the sibling in-flight call and worker.
    let multi_decl = br#"{
        "id":"demo.notifications","name":"Local reader","version":"0.0.1","api_version":"0.0.10",
        "protocol":2,"abi":2,"entry":"plugin.wasm","permissions":["read_selected_resource","notifications"],
        "viewer":{"experiment":1,"extensions":[],"magic_hex":"66697273740a"}
    }"#;
    let multi_f = Fixture::with_manifest(test_module(TOAST), multi_decl);
    let mut multi_session = Session::enabled(multi_f.owner.clone(), WINDOW);
    let notify_access = access();
    let deadline = Instant::now() + MAX_TIME;
    multi_session
        .grant(&multi_f.index, Requester::User, notify_access, deadline)
        .unwrap();
    let notify_binding = multi_session.bind(&multi_f.index, notify_access).unwrap();
    let live_notify = multi_session
        .begin(
            &multi_f.index,
            &notify_binding,
            WINDOW,
            notify_access,
            deadline,
        )
        .unwrap();
    let third_dir = Directory::new(WINDOW, [ITEM]).unwrap();
    let third_input = third_dir
        .open(ITEM, BYTES.len() as u64, Instant::now() + MAX_TIME)
        .unwrap();
    let third_offer = third_input.offers(&multi_f.index).remove(0);
    multi_session
        .grant(
            &multi_f.index,
            Requester::User,
            third_offer.access(),
            third_input.expires(),
        )
        .unwrap();
    let third_binding = multi_session
        .bind(&multi_f.index, third_offer.access())
        .unwrap();
    let third_call = multi_session
        .begin(
            &multi_f.index,
            &third_binding,
            WINDOW,
            third_offer.access(),
            third_input.expires(),
        )
        .unwrap();
    third_dir.revoke();
    assert_eq!(
        crate::runner::viewer::link_viewer_input(
            &mut multi_session,
            third_input.token(),
            &third_call,
        ),
        Err(ErrorCode::Cancelled)
    );
    assert!(third_call.cancel_token().is_cancelled());
    assert!(multi_session.is_active());
    assert!(!live_notify.cancel_token().is_cancelled());
    assert!(!live_notify.worker().is_cancelled());
}
