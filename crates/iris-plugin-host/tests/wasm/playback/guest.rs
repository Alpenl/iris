use iris_api::v2::{Generation, HostEvent, Id, pack};

// The guest advances a private cursor only on byte-exact Window messages.
// Reopening it on each callback, losing a seek or leaking any title traps.
pub(super) fn guest(
    window: Id,
    generation: Generation,
    command: &str,
    events: &[(Generation, HostEvent<()>)],
    reply: Option<&str>,
) -> Vec<u8> {
    use std::fmt::Write as _;
    let mut expected = String::new();
    let start = (
        generation,
        HostEvent::Command {
            id: command.into(),
            snapshot: None,
        },
    );
    for (generation, body) in std::iter::once(&start).chain(events) {
        let message = HostEvent::Window {
            window,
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
    wat::parse_str(format!(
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
    .unwrap()
}
