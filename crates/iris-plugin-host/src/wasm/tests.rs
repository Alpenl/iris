use super::*;
use iris_api::v2::pack;
use iris_base::rt::Deadline;
use std::time::{Duration, Instant};

/// A binary v2 guest with a static reply for queue and boundary tests.
pub(crate) fn test_module(reply: &[u8]) -> Vec<u8> {
    test_exchange(None, reply)
}

/// Optionally have the guest itself reject a different wire envelope.
pub(crate) fn test_exchange(expected: Option<&[u8]>, reply: &[u8]) -> Vec<u8> {
    use std::fmt::Write;
    let mut checks = String::new();
    if let Some(input) = expected {
        assert!(input.len() < 1024);
        writeln!(
            checks,
            "local.get 1 i32.const {} i32.ne if unreachable end",
            input.len()
        )
        .unwrap();
        for (i, byte) in input.iter().enumerate() {
            writeln!(
                checks,
                "local.get 0 i32.load8_u offset={i} i32.const {byte} i32.ne if unreachable end"
            )
            .unwrap();
        }
    }
    assert!(reply.len() <= MESSAGE_LIMIT);
    let mut escaped = String::new();
    for byte in reply {
        write!(escaped, "\\{byte:02x}").unwrap();
    }
    let output = if reply.is_empty() {
        0
    } else {
        pack(131072, reply.len() as u32)
    };
    wat::parse_str(format!(
        r#"(module (memory (export "memory") 3)
        (data (i32.const 131072) "{escaped}")
        (func (export "iris_abi_version") (result i32) i32.const 2)
        (func (export "iris_alloc") (param i32) (result i32) i32.const 1024)
        (func (export "iris_dealloc") (param i32 i32))
        (func (export "iris_on_event") (param i32 i32) (result i64) {checks} i64.const {output}))"#
    ))
    .unwrap()
}

fn gate(executor: &Executor) -> Gate {
    Gate {
        worker: CancelToken::new(),
        operation: CancelToken::new(),
        stop: executor.timer.stop.clone(),
        deadline: Deadline::after(Duration::from_secs(30)),
    }
}

fn module(extra: &str, body: &str) -> Vec<u8> {
    wat::parse_str(format!(
        r#"(module {extra}
        (memory (export "memory") 1)
        (func (export "iris_abi_version") (result i32) i32.const 2)
        (func (export "iris_alloc") (param i32) (result i32) i32.const 1024)
        (func (export "iris_dealloc") (param i32 i32))
        (func (export "iris_on_event") (param i32 i32) (result i64) {body}))"#
    ))
    .unwrap()
}

fn open(executor: &Executor, wasm: &[u8]) -> Result<Guest, ErrorCode> {
    let engine = &executor.timer.engine;
    Guest::open(
        engine,
        &guest::compile(engine, wasm)?,
        gate(executor),
        Mode::Control,
    )
}

#[test]
fn pulley_uses_the_v2_exports_and_rechecks_memory_after_growth() {
    let executor = Executor::new().unwrap();
    assert!(executor.timer.engine.is_pulley());
    let raw = br#"{"ok":[{"command":"show_toast","message":"Hi"}]}"#;
    let mut guest = open(&executor, &super::test_module(raw)).unwrap();
    assert_eq!(guest.invoke(b"{}").unwrap(), raw);
    let grown = module(
        "",
        &format!(
            "i32.const 1 memory.grow drop i32.const 65536 i32.const 65 i32.store8 i64.const {}",
            pack(65536, 1)
        ),
    );
    assert_eq!(
        open(&executor, &grown).unwrap().invoke(b"{}").unwrap(),
        b"A"
    );
    let mut empty = open(&executor, &test_module(b"")).unwrap();
    assert_eq!(empty.invoke(&[]), Err(ErrorCode::InvalidArgument));
    assert_eq!(
        empty.invoke(&vec![0; MESSAGE_LIMIT + 1]),
        Err(ErrorCode::QuotaExceeded)
    );
    assert_eq!(empty.invoke(b"{}").unwrap(), br#"{"ok":[]}"#);
}

#[test]
fn oversized_aliased_and_invalid_output_ranges_fail_closed() {
    let executor = Executor::new().unwrap();
    for (ptr, len, expected) in [
        (1024, 2, ErrorCode::InvalidArgument),
        (1023, 2, ErrorCode::InvalidArgument),
        (0, 1, ErrorCode::InvalidArgument),
        (30, 0, ErrorCode::InvalidArgument),
        (65535, 2, ErrorCode::RangeInvalid),
        (1, MESSAGE_LIMIT as u32 + 1, ErrorCode::QuotaExceeded),
    ] {
        let wasm = module("", &format!("i64.const {}", pack(ptr, len)));
        assert_eq!(open(&executor, &wasm).unwrap().invoke(b"{}"), Err(expected));
    }
}

#[test]
fn rejects_non_v2_guest_foreign_imports_and_oversized_initial_resources() {
    let executor = Executor::new().unwrap();
    for (wat, expected) in [
        (
            r#"(module (memory (export "memory") 1)
            (func (export "iris_abi_version") (result i32) i32.const 1)
            (func (export "iris_alloc") (param i32) (result i32) i32.const 1)
            (func (export "iris_dealloc") (param i32 i32))
            (func (export "iris_on_event") (param i32 i32) (result i64) i64.const 0))"#,
            ErrorCode::Unsupported,
        ),
        (
            r#"(module (memory (export "memory") 2049))"#,
            ErrorCode::QuotaExceeded,
        ),
        (
            r#"(module (memory (export "memory") 1) (table 16385 funcref))"#,
            ErrorCode::QuotaExceeded,
        ),
        (
            r#"(module (import "wasi_snapshot_preview1" "proc_exit" (func (param i32)))
            (memory (export "memory") 1))"#,
            ErrorCode::Unsupported,
        ),
        (
            r#"(module (import "iris_v2" "host_clock" (func)) (memory (export "memory") 1))"#,
            ErrorCode::Unsupported,
        ),
    ] {
        assert_eq!(
            open(&executor, &wat::parse_str(wat).unwrap()).err(),
            Some(expected)
        );
    }
    let clock = module(
        r#"(import "iris_v2" "host_clock" (func $clock (param i32) (result i64)))"#,
        "i32.const 0 call $clock",
    );
    assert_eq!(
        open(&executor, &clock).unwrap().invoke(b"{}"),
        Err(ErrorCode::Denied)
    );
    let start = module(
        r#"(import "iris_v2" "host_submit" (func $submit (param i32 i32) (result i64)))
        (func $start i32.const 0 i32.const 0 call $submit drop) (start $start)"#,
        "i64.const 0",
    );
    assert_eq!(open(&executor, &start).err(), Some(ErrorCode::Denied));
    let grow = module("", "i32.const 2048 memory.grow drop i64.const 0");
    assert!(open(&executor, &grow).unwrap().invoke(b"{}").is_err());
}

#[test]
fn old_modes_have_no_blob_access_even_inside_a_well_formed_event() {
    let executor = Executor::new().unwrap();
    let engine = &executor.timer.engine;
    for (import, attempt) in [
        (
            r#"(import "iris_v2" "host_blob_len" (func $op (param i64)(result i64)))"#,
            "i64.const 1 call $op",
        ),
        (
            r#"(import "iris_v2" "host_blob_read" (func $op (param i64 i64 i32 i32)(result i64)))"#,
            "i64.const 1 i64.const 0 i32.const 16 i32.const 1 call $op",
        ),
        (
            r#"(import "iris_v2" "host_close" (func $op (param i64)(result i32)))"#,
            "i64.const 1 call $op",
        ),
    ] {
        let wasm = module(import, &format!("{attempt} drop i64.const 0"));
        let code = guest::compile(engine, &wasm).unwrap();
        for mode in [
            Mode::Control,
            Mode::PreviewNotifications,
            Mode::Overlay,
            Mode::HostPanel,
        ] {
            let mut guest = Guest::open(engine, &code, gate(&executor), mode).unwrap();
            assert_eq!(guest.invoke(b"{}"), Err(ErrorCode::Denied));
        }
    }
}

#[test]
fn loop_is_bounded_even_without_timer_and_cancelled_work_cannot_rearm() {
    let executor = Executor::new().unwrap();
    let wasm = module("", "loop $forever br $forever end i64.const 0");
    let mut guest = open(&executor, &wasm).unwrap();
    guest.limit_test_fuel(1000);
    assert_eq!(guest.invoke(b"{}"), Err(ErrorCode::QuotaExceeded));
    let mut fresh = open(&executor, &test_module(b"")).unwrap();
    let mut expired = gate(&executor);
    expired.deadline = Deadline::at(Instant::now());
    assert_eq!(fresh.rearm(expired), Err(ErrorCode::Timeout));
    let cancelled = gate(&executor);
    cancelled.operation.cancel();
    assert_eq!(fresh.rearm(cancelled), Err(ErrorCode::Cancelled));
    executor.ticker().stop();
    assert_eq!(fresh.invoke(b"{}"), Err(ErrorCode::Cancelled));
}
