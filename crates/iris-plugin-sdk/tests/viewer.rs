//! Exercise the public viewer entry point without opening any files.
use iris_plugin_sdk::{
    api::v2::{Capability, ErrorCode, HostCommand, HostEvent, Id, WireU64},
    client::Init,
    serde_json::Value,
    testing::{MockHost, scoped_event},
    viewer::{ViewerInput, ViewerResult, dispatch},
};

fn input() -> ViewerInput {
    ViewerInput {
        request_id: Id(11),
        size: WireU64(12),
        offset: WireU64(0),
        blob: Id(21),
        len: 12,
        locator: Some("line-2".into()),
    }
}

fn event(input: ViewerInput) -> HostEvent<Value> {
    scoped_event(7, Default::default(), HostEvent::ViewerInput { input })
}

fn display(locator: &str) -> ViewerResult {
    ViewerResult::Display {
        title: "Two lines".into(),
        text: "second".into(),
        locator: locator.into(),
        previous: Some("line-1".into()),
        next: None,
    }
}

#[test]
fn optional_viewer_requires_both_the_new_contract_and_its_own_grant() {
    let viewer = Capability::ReadSelectedResource;
    let mut init = Init {
        protocol: 2,
        abi: 2,
        api_version: "0.0.10".into(),
        capabilities: [Capability::ReadLocalFiles].into(),
        ..Init::default()
    };
    assert!(!init.supports("0.0.10", viewer));
    init.capabilities.insert(viewer);
    assert!(init.supports("0.0.10", viewer));
    for old in ["0.0.3", "0.1.8", "0.0.9"] {
        init.api_version = old.into();
        assert!(!init.supports("0.0.10", viewer));
    }
}

#[test]
fn each_read_consumes_only_its_own_blob_and_echoes_the_new_request() {
    let mut host = MockHost::default();
    host.insert_blob(Id(21), b"first\nsecond".to_vec());
    host.insert_blob(Id(22), b"second".to_vec());
    let read = dispatch(&mut host, event(input()), |meta, bytes| {
        assert_eq!(meta.locator.as_deref(), Some("line-2"));
        assert_eq!(bytes, b"first\nsecond");
        Ok(ViewerResult::Read {
            offset: WireU64(6),
            len: 6,
        })
    })
    .unwrap();
    assert!(matches!(
        read.as_slice(),
        [HostCommand::ViewerResult {
            request_id: Id(11),
            result: ViewerResult::Read {
                offset: WireU64(6),
                len: 6
            }
        }]
    ));
    assert_eq!(host.taken_blobs, [Id(21)]);

    let part = ViewerInput {
        request_id: Id(12),
        blob: Id(22),
        offset: WireU64(6),
        len: 6,
        ..input()
    };
    let result = dispatch(&mut host, event(part), |meta, bytes| {
        assert_eq!(meta.offset.0, 6);
        assert_eq!(bytes, b"second");
        Ok(display(meta.locator.as_deref().unwrap()))
    })
    .unwrap();
    assert!(matches!(
        result.as_slice(),
        [HostCommand::ViewerResult {
            request_id: Id(12),
            result: ViewerResult::Display { text, locator, .. }
        }] if text == "second" && locator == "line-2"
    ));
    assert_eq!(host.taken_blobs, [Id(21), Id(22)]);
    assert!(host.blobs.is_empty() && host.tasks.is_empty());
}

#[test]
fn rejects_unscoped_nested_or_invalid_input_before_taking_any_handle() {
    let mut host = MockHost::default();
    host.insert_blob(Id(21), b"first\nsecond".to_vec());
    for bad in [
        HostEvent::ViewerInput { input: input() },
        scoped_event(8, Default::default(), event(input())),
        scoped_event(
            0,
            Default::default(),
            HostEvent::ViewerInput { input: input() },
        ),
        event(ViewerInput {
            request_id: Id(0),
            ..input()
        }),
        event(ViewerInput {
            offset: WireU64(u64::MAX),
            ..input()
        }),
    ] {
        assert!(dispatch(&mut host, bad, |_, _| unreachable!()).is_err());
    }
    for other in [
        HostEvent::Unknown,
        scoped_event(7, Default::default(), HostEvent::Unknown),
    ] {
        assert!(
            dispatch(&mut host, other, |_, _| unreachable!())
                .unwrap()
                .is_empty()
        );
    }
    assert!(host.taken_blobs.is_empty() && host.closed.is_empty());
    assert!(host.blobs.contains_key(&Id(21)));
}

#[test]
fn mismatched_blob_is_consumed_once_and_replay_is_stale() {
    let mut host = MockHost::default();
    for bytes in [b"first".as_slice(), b"first\nsecond!"] {
        host.insert_blob(Id(21), bytes.to_vec());
        assert_eq!(
            dispatch(&mut host, event(input()), |_, _| unreachable!()).unwrap_err(),
            ErrorCode::RangeInvalid
        );
        assert_eq!(
            dispatch(&mut host, event(input()), |_, _| unreachable!()).unwrap_err(),
            ErrorCode::StaleHandle
        );
    }
}

#[test]
fn rejects_out_of_bounds_read_or_changed_locator_and_preserves_guest_errors() {
    let mut host = MockHost::default();
    for result in [
        ViewerResult::Read {
            offset: WireU64(7),
            len: 6,
        },
        display("line-3"),
        display("../invalid"),
    ] {
        host.insert_blob(Id(21), b"first\nsecond".to_vec());
        assert!(dispatch(&mut host, event(input()), |_, _| Ok(result)).is_err());
        assert!(host.blobs.is_empty());
    }
    host.insert_blob(Id(21), b"first\nsecond".to_vec());
    assert_eq!(
        dispatch(&mut host, event(input()), |_, _| Err(
            ErrorCode::Unsupported
        ))
        .unwrap_err(),
        ErrorCode::Unsupported
    );
    assert!(host.blobs.is_empty() && host.tasks.is_empty());
}
