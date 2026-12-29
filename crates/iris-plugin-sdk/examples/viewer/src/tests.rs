use super::*;
use iris_plugin_sdk::{
    api::v2::{Capability, HostCommand, HostEvent, Id, MESSAGE_LIMIT, Manifest, WireU64},
    json,
    testing::{MockHost, scoped_event},
    viewer,
};

const SAMPLE: &[u8] = b"first\nsecond";

#[test]
fn manifest_uses_only_the_selected_resource_and_matches_without_a_filename() {
    let manifest: Manifest = json::decode(include_bytes!("../plugin.json"), MESSAGE_LIMIT).unwrap();
    manifest.validate_extended().unwrap();
    assert!(manifest.supports_viewer());
    assert_eq!(manifest.api_version.as_deref(), Some("0.0.10"));
    assert_eq!(manifest.permissions, [Capability::ReadSelectedResource]);
    let spec = manifest.viewer.unwrap();
    assert!(spec.matches(None, SAMPLE));
    assert!(!spec.matches(None, b"other\nsecond"));
}

fn open(bytes: &[u8], locator: Option<&str>) -> Result<ViewerResult, ErrorCode> {
    let mut host = MockHost::default();
    host.insert_blob(Id(21), bytes.to_vec());
    let event = scoped_event(
        7,
        Default::default(),
        HostEvent::ViewerInput {
            input: ViewerInput {
                request_id: Id(11),
                size: WireU64(bytes.len() as u64),
                offset: WireU64(0),
                blob: Id(21),
                len: bytes.len() as u32,
                locator: locator.map(str::to_owned),
            },
        },
    );
    let result = viewer::dispatch(&mut host, event, render);
    assert_eq!(host.taken_blobs, [Id(21)]);
    assert!(host.blobs.is_empty() && host.tasks.is_empty());
    let mut commands = result?;
    assert_eq!(commands.len(), 1);
    let Some(HostCommand::ViewerResult {
        request_id: Id(11),
        result,
    }) = commands.pop()
    else {
        panic!("expected a viewer reply for this input");
    };
    Ok(result)
}

#[test]
fn forward_back_and_restored_locations_do_not_need_guest_memory() {
    let first = open(SAMPLE, None).unwrap();
    assert!(matches!(
        &first,
        ViewerResult::Display { title, text, locator, previous: None, next: Some(next) }
            if title == "Two lines" && text == "first" && locator == "line-1" && next == "line-2"
    ));
    assert!(matches!(
        open(SAMPLE, Some("line-2")).unwrap(),
        ViewerResult::Display { text, locator, previous: Some(previous), next: None, .. }
            if text == "second" && locator == "line-2" && previous == "line-1"
    ));
    assert_eq!(open(SAMPLE, Some("line-1")).unwrap(), first);
    assert!(matches!(
        open("first\n第二行".as_bytes(), Some("line-2")).unwrap(),
        ViewerResult::Display { text, .. } if text == "第二行"
    ));
}

#[test]
fn unavailable_location_or_bad_input_does_not_fall_back_to_the_first_line() {
    assert_eq!(open(SAMPLE, Some("line-3")), Err(ErrorCode::Unsupported));
    for bad in [
        b"first".as_slice(),
        b"other\nsecond",
        b"first\n ",
        b"first\n\xff",
        b"first\nb\nc",
    ] {
        assert!(open(bad, None).is_err());
    }
    let mut large = b"first\n".to_vec();
    large.resize(256, b'x');
    assert!(open(&large, None).is_ok());
    large.push(b'x');
    assert!(open(&large, None).is_err());
}
