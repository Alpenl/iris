use super::*;
use iris_plugin_sdk::{
    api::{
        OverlayNode,
        v2::{Generation, Id},
    },
    serde_json::json,
    testing::{MockHost, completed_ok, scoped_event},
};

fn scoped(window: u64, seek: u64, body: HostEvent<Value>) -> HostEvent<Value> {
    scoped_event(
        window,
        Generation {
            seek: Id(seek),
            ..Generation::default()
        },
        body,
    )
}
fn completion(id: u64, mode: &str) -> HostEvent<Value> {
    completed_ok(Id(id), json!({"store_value": mode, "revision": "1"}))
}
#[test]
fn persisted_modes_are_window_scoped_and_late_reads_cannot_override_actions() {
    let mut plugin = Guides::default();
    let mut host = MockHost::default();
    plugin
        .event(
            scoped(1, 0, HostEvent::WindowOpened { snapshot: None }),
            &mut host,
        )
        .unwrap();
    plugin
        .event(
            scoped(2, 0, HostEvent::WindowOpened { snapshot: None }),
            &mut host,
        )
        .unwrap();
    let first = plugin
        .event(scoped(1, 0, completion(1, "thirds")), &mut host)
        .unwrap();
    assert!(first.iter().any(|c| matches!(c, HostCommand::SetOverlay { nodes } if matches!(nodes.as_slice(), [OverlayNode::Grid { cols: 3, .. }]))));
    plugin
        .event(
            scoped(
                2,
                0,
                HostEvent::Command {
                    id: "cross".into(),
                    snapshot: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    // The second window's slow initial read must not undo its user action.
    let late = plugin
        .event(scoped(2, 0, completion(2, "thirds")), &mut host)
        .unwrap();
    assert!(
        !late
            .iter()
            .any(|c| matches!(c, HostCommand::SetOverlay { .. }))
    );
    assert!(matches!(
        host.tasks.back().map(|(_, task)| task),
        Some(Task::StateWrite { value: Some(v), .. }) if v == "cross"
    ));
    let first_cycle = plugin
        .event(
            scoped(
                1,
                0,
                HostEvent::Command {
                    id: "cycle".into(),
                    snapshot: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(first_cycle.iter().any(
        |c| matches!(c, HostCommand::SetStatuses { badges } if badges.len() == 1 && badges[0].text == "黄金分割")
    ));
    let stale = plugin
        .event(scoped(2, 1, completion(2, "safe")), &mut host)
        .unwrap();
    assert!(stale.is_empty());
    plugin
        .event(HostEvent::WindowClosed { window: Id(2) }, &mut host)
        .unwrap();
    let reopened = plugin
        .event(
            scoped(2, 0, HostEvent::WindowOpened { snapshot: None }),
            &mut host,
        )
        .unwrap();
    assert!(
        reopened
            .iter()
            .any(|c| matches!(c, HostCommand::SetOverlay { nodes } if nodes.is_empty()))
    );
    assert!(
        reopened
            .iter()
            .any(|c| matches!(c, HostCommand::SetStatuses { badges } if badges.is_empty()))
    );
}

#[test]
fn extra_windows_past_cap_are_ignored_without_failing_plugin() {
    let mut plugin = Guides::default();
    let mut host = MockHost::default();
    for id in 1..=4 {
        plugin
            .event(
                scoped(id, 0, HostEvent::WindowOpened { snapshot: None }),
                &mut host,
            )
            .unwrap();
    }
    let fifth = plugin
        .event(
            scoped(5, 0, HostEvent::WindowOpened { snapshot: None }),
            &mut host,
        )
        .expect("5th window must not fail control actor with fatal error");
    assert!(fifth.is_empty());
}

#[test]
fn settings_command_syncs_sidebar_and_focuses_browse_tab() {
    let manifest: iris_plugin_sdk::api::v2::Manifest =
        iris_plugin_sdk::serde_json::from_str(include_str!("../plugin.json")).unwrap();
    manifest.validate().unwrap();
    assert_eq!(manifest.api_version.as_deref(), Some("0.0.9"));
    assert!(
        manifest
            .check_api_compatibility(iris_plugin_sdk::api::PLUGIN_API_VERSION)
            .is_compatible()
    );

    let mut plugin = Guides::default();
    let mut host = MockHost::default();
    plugin
        .event(
            iris_plugin_sdk::testing::init_event(iris_plugin_sdk::api::v2::Role::Control),
            &mut host,
        )
        .unwrap();
    let cmds = plugin
        .event(
            scoped(
                1,
                0,
                HostEvent::Command {
                    id: "settings".into(),
                    snapshot: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(
        cmds.iter()
            .any(|c| matches!(c, HostCommand::SetSidebar { panel: Some(_) }))
    );
    assert!(cmds.iter().any(|c| matches!(
        c,
        HostCommand::FocusSidebar {
            open: Some(true),
            mode: Some(SidebarTab::Browse),
        }
    )));
}

#[test]
fn media_and_seek_advances_keep_pending_write_serialized_until_context_reset() {
    let mut plugin = Guides::default();
    let mut host = MockHost::default();
    let gen0 = Generation {
        media: Id(1),
        seek: Id(0),
        context: Id(1),
    };
    let gen_seek = Generation {
        media: Id(1),
        seek: Id(1),
        context: Id(1),
    };
    let gen_media = Generation {
        media: Id(2),
        seek: Id(0),
        context: Id(1),
    };
    let gen_context = Generation {
        media: Id(2),
        seek: Id(0),
        context: Id(2),
    };

    // Open window and settle initial read.
    plugin
        .event(
            scoped_event(1, gen0, HostEvent::WindowOpened { snapshot: None }),
            &mut host,
        )
        .unwrap();
    let (read_op, _) = host.pop();
    plugin
        .event(
            scoped_event(1, gen0, completion(read_op.0, "off")),
            &mut host,
        )
        .unwrap();

    // First cycle queues StateWrite("thirds") in flight; second cycle sets desired = "golden"
    // without starting a concurrent second write.
    plugin
        .event(
            scoped_event(
                1,
                gen0,
                HostEvent::Command {
                    id: "cycle".into(),
                    snapshot: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    let (write_thirds_op, task) = host.pop();
    assert!(matches!(
        task,
        Task::StateWrite { value: Some(ref v), .. } if v == "thirds"
    ));

    plugin
        .event(
            scoped_event(
                1,
                gen0,
                HostEvent::Command {
                    id: "cycle".into(),
                    snapshot: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(
        host.tasks.is_empty(),
        "second write must wait while first StateWrite is in flight"
    );

    // Seek and media advances (same context) must NOT drop the in-flight StateWrite or launch
    // a concurrent overlapping write.
    for next_gen in [gen_seek, gen_media] {
        plugin
            .event(
                scoped_event(
                    1,
                    next_gen,
                    HostEvent::StateChanged {
                        generation: next_gen,
                        snapshot: Default::default(),
                    },
                ),
                &mut host,
            )
            .unwrap();
        assert!(
            host.tasks.is_empty(),
            "media/seek advance must preserve in-flight StateWrite without concurrent overlap"
        );
    }

    // Completing the first write now flushes the queued "golden" write strictly in order.
    plugin
        .event(
            scoped_event(
                1,
                gen_media,
                completed_ok(write_thirds_op, json!({"stored": true, "revision": "2"})),
            ),
            &mut host,
        )
        .unwrap();
    let (_write_golden_op, task) = host.pop();
    assert!(matches!(
        task,
        Task::StateWrite { value: Some(ref v), .. } if v == "golden"
    ));

    // Context generation change DOES clear revoked ops and re-queues the interrupted write.
    plugin
        .event(
            scoped_event(
                1,
                gen_context,
                HostEvent::StateChanged {
                    generation: gen_context,
                    snapshot: Default::default(),
                },
            ),
            &mut host,
        )
        .unwrap();
    let (_retried_op, task) = host.pop();
    assert!(matches!(
        task,
        Task::StateWrite { value: Some(ref v), .. } if v == "golden"
    ));
}

struct FlakyWriteHost {
    inner: MockHost,
    write_errors: std::collections::VecDeque<ErrorCode>,
    write_attempts: usize,
}

impl Host for FlakyWriteHost {
    fn submit(&mut self, task: &Task) -> Result<Id, ErrorCode> {
        if matches!(task, Task::StateWrite { .. }) {
            self.write_attempts += 1;
            if let Some(err) = self.write_errors.pop_front() {
                return Err(err);
            }
        }
        self.inner.submit(task)
    }

    fn blob(&mut self, bytes: &[u8]) -> Result<Id, ErrorCode> {
        self.inner.blob(bytes)
    }

    fn take_blob(&mut self, id: Id) -> Result<Vec<u8>, ErrorCode> {
        self.inner.take_blob(id)
    }

    fn close(&mut self, id: Id) {
        self.inner.close(id);
    }

    fn random(&mut self, bytes: &mut [u8]) -> Result<(), ErrorCode> {
        self.inner.random(bytes)
    }

    fn clock(&mut self, monotonic: bool) -> Result<Id, ErrorCode> {
        self.inner.clock(monotonic)
    }
}

#[test]
fn desired_write_survives_submit_backpressure_and_bounds_retries() {
    use iris_plugin_sdk::testing::completed_err;

    let mut plugin = Guides::default();
    let mut host = FlakyWriteHost {
        inner: MockHost::default(),
        write_errors: std::collections::VecDeque::from([ErrorCode::Backpressure]),
        write_attempts: 0,
    };

    // Open window and finish initial read.
    plugin
        .event(
            scoped(1, 0, HostEvent::WindowOpened { snapshot: None }),
            &mut host,
        )
        .unwrap();
    let (read_op, _) = host.inner.pop();
    plugin
        .event(scoped(1, 0, completion(read_op.0, "off")), &mut host)
        .unwrap();

    // 1. Immediate submit Backpressure retains `desired` without emitting failure toast.
    let cmds = plugin
        .event(
            scoped(
                1,
                0,
                HostEvent::Command {
                    id: "thirds".into(),
                    snapshot: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    assert_eq!(host.write_attempts, 1);
    assert!(host.inner.tasks.is_empty());
    assert!(
        !cmds.iter().any(
            |c| matches!(c, HostCommand::ShowToast { message } if message.contains("尚未保存"))
        ),
        "transient Backpressure must retry before reporting save failure"
    );

    // Next event retries and persists `"thirds"`.
    plugin
        .event(
            scoped(
                1,
                0,
                HostEvent::StateChanged {
                    generation: Generation::default(),
                    snapshot: Default::default(),
                },
            ),
            &mut host,
        )
        .unwrap();
    assert_eq!(host.write_attempts, 2);
    let (write_op, task) = host.inner.pop();
    assert!(matches!(
        task,
        Task::StateWrite { value: Some(ref v), .. } if v == "thirds"
    ));

    // 2. Async completion Backpressure whose retry submit ALSO hits Backpressure does NOT
    //    double-submit in the same event and still succeeds on the following event.
    host.write_errors.push_back(ErrorCode::Backpressure);
    let attempts_before = host.write_attempts;
    let cmds = plugin
        .event(
            scoped(
                1,
                0,
                completed_err(write_op, ErrorCode::Backpressure, Some("busy")),
            ),
            &mut host,
        )
        .unwrap();
    assert_eq!(
        host.write_attempts,
        attempts_before + 1,
        "must attempt at most one retry submit per event"
    );
    assert!(host.inner.tasks.is_empty());
    assert!(cmds.is_empty());

    plugin
        .event(
            scoped(
                1,
                0,
                HostEvent::StateChanged {
                    generation: Generation::default(),
                    snapshot: Default::default(),
                },
            ),
            &mut host,
        )
        .unwrap();
    let (retry_op, task) = host.inner.pop();
    assert!(matches!(
        task,
        Task::StateWrite { value: Some(ref v), .. } if v == "thirds"
    ));
    plugin
        .event(
            scoped(
                1,
                0,
                completed_ok(retry_op, json!({"stored": true, "revision": "2"})),
            ),
            &mut host,
        )
        .unwrap();

    // 3. Persistent Backpressure exhausts retry budget (tries 0..=3) and emits failure toast once.
    host.write_errors.extend([
        ErrorCode::Backpressure,
        ErrorCode::Backpressure,
        ErrorCode::Backpressure,
        ErrorCode::Backpressure,
    ]);
    let cmds0 = plugin
        .event(
            scoped(
                1,
                0,
                HostEvent::Command {
                    id: "cross".into(),
                    snapshot: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(
        !cmds0.iter().any(
            |c| matches!(c, HostCommand::ShowToast { message } if message.contains("尚未保存"))
        )
    );
    for attempt in 1..=2 {
        let cmds = plugin
            .event(
                scoped(
                    1,
                    0,
                    HostEvent::StateChanged {
                        generation: Generation::default(),
                        snapshot: Default::default(),
                    },
                ),
                &mut host,
            )
            .unwrap();
        assert!(
            cmds.is_empty(),
            "attempt {attempt} should still be within retry budget"
        );
    }
    let exhausted = plugin
        .event(
            scoped(
                1,
                0,
                HostEvent::StateChanged {
                    generation: Generation::default(),
                    snapshot: Default::default(),
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(matches!(
        exhausted.as_slice(),
        [HostCommand::ShowToast { message }] if message.contains("尚未保存")
    ));
    // Subsequent events must not keep retrying or spamming toasts.
    let after = plugin
        .event(
            scoped(
                1,
                0,
                HostEvent::StateChanged {
                    generation: Generation::default(),
                    snapshot: Default::default(),
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(after.is_empty());
    assert!(host.inner.tasks.is_empty());
}

struct FlakyReadHost {
    inner: MockHost,
    read_errors: std::collections::VecDeque<ErrorCode>,
    read_attempts: usize,
}

impl Host for FlakyReadHost {
    fn submit(&mut self, task: &Task) -> Result<Id, ErrorCode> {
        if matches!(task, Task::StateRead { .. }) {
            self.read_attempts += 1;
            if let Some(err) = self.read_errors.pop_front() {
                return Err(err);
            }
        }
        self.inner.submit(task)
    }

    fn blob(&mut self, bytes: &[u8]) -> Result<Id, ErrorCode> {
        self.inner.blob(bytes)
    }

    fn take_blob(&mut self, id: Id) -> Result<Vec<u8>, ErrorCode> {
        self.inner.take_blob(id)
    }

    fn close(&mut self, id: Id) {
        self.inner.close(id);
    }

    fn random(&mut self, bytes: &mut [u8]) -> Result<(), ErrorCode> {
        self.inner.random(bytes)
    }

    fn clock(&mut self, monotonic: bool) -> Result<Id, ErrorCode> {
        self.inner.clock(monotonic)
    }
}

#[test]
fn synchronous_state_read_denial_degrades_once_without_infinite_retries() {
    let mut plugin = Guides::default();
    let mut host = FlakyReadHost {
        inner: MockHost::default(),
        read_errors: std::collections::VecDeque::from([
            ErrorCode::Denied,
            ErrorCode::Denied,
            ErrorCode::Denied,
        ]),
        read_attempts: 0,
    };

    let opened = plugin
        .event(
            scoped(1, 0, HostEvent::WindowOpened { snapshot: None }),
            &mut host,
        )
        .unwrap();
    assert_eq!(host.read_attempts, 1);
    assert!(
        opened.iter().any(
            |c| matches!(c, HostCommand::ShowToast { message } if message.contains("辅助线配置未读取"))
        ),
        "permanent sync read error must emit degraded notice immediately"
    );

    for _ in 0..5 {
        let cmds = plugin
            .event(
                scoped(
                    1,
                    0,
                    HostEvent::StateChanged {
                        generation: Generation::default(),
                        snapshot: Default::default(),
                    },
                ),
                &mut host,
            )
            .unwrap();
        assert!(cmds.is_empty());
    }
    assert_eq!(
        host.read_attempts, 1,
        "denied initial StateRead must never be retried on subsequent events"
    );
}

#[test]
fn synchronous_state_read_backpressure_recovers_and_bounds_retries() {
    // 1. Transient sync Backpressure succeeds on the next event.
    let mut plugin = Guides::default();
    let mut host = FlakyReadHost {
        inner: MockHost::default(),
        read_errors: std::collections::VecDeque::from([ErrorCode::Backpressure]),
        read_attempts: 0,
    };
    let opened = plugin
        .event(
            scoped(1, 0, HostEvent::WindowOpened { snapshot: None }),
            &mut host,
        )
        .unwrap();
    assert_eq!(host.read_attempts, 1);
    assert!(!opened.iter().any(
        |c| matches!(c, HostCommand::ShowToast { message } if message.contains("辅助线配置未读取"))
    ));
    plugin
        .event(
            scoped(
                1,
                0,
                HostEvent::StateChanged {
                    generation: Generation::default(),
                    snapshot: Default::default(),
                },
            ),
            &mut host,
        )
        .unwrap();
    assert_eq!(host.read_attempts, 2);
    let (read_op, _) = host.inner.pop();
    let restored = plugin
        .event(scoped(1, 0, completion(read_op.0, "thirds")), &mut host)
        .unwrap();
    assert!(
        restored
            .iter()
            .any(|c| matches!(c, HostCommand::SetOverlay { nodes } if !nodes.is_empty()))
    );

    // 2. Persistent sync Backpressure stops after bounded budget (tries 0..=3) and emits toast once.
    let mut plugin = Guides::default();
    let mut host = FlakyReadHost {
        inner: MockHost::default(),
        read_errors: std::collections::VecDeque::from([
            ErrorCode::Backpressure,
            ErrorCode::Backpressure,
            ErrorCode::Backpressure,
            ErrorCode::Backpressure,
            ErrorCode::Backpressure,
        ]),
        read_attempts: 0,
    };
    let opened = plugin
        .event(
            scoped(1, 0, HostEvent::WindowOpened { snapshot: None }),
            &mut host,
        )
        .unwrap();
    assert!(!opened.iter().any(
        |c| matches!(c, HostCommand::ShowToast { message } if message.contains("辅助线配置未读取"))
    ));
    for _ in 0..2 {
        let cmds = plugin
            .event(
                scoped(
                    1,
                    0,
                    HostEvent::StateChanged {
                        generation: Generation::default(),
                        snapshot: Default::default(),
                    },
                ),
                &mut host,
            )
            .unwrap();
        assert!(cmds.is_empty());
    }
    let exhausted = plugin
        .event(
            scoped(
                1,
                0,
                HostEvent::StateChanged {
                    generation: Generation::default(),
                    snapshot: Default::default(),
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(matches!(
        exhausted.as_slice(),
        [HostCommand::ShowToast { message }] if message.contains("辅助线配置未读取")
    ));
    assert_eq!(host.read_attempts, 4);
    let after = plugin
        .event(
            scoped(
                1,
                0,
                HostEvent::StateChanged {
                    generation: Generation::default(),
                    snapshot: Default::default(),
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(after.is_empty());
    assert_eq!(host.read_attempts, 4);
}
