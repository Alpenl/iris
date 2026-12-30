use super::*;
use iris_plugin_sdk::{
    api::v2::{Capability, HostCommand, HostEvent, Id, MESSAGE_LIMIT, Manifest, WireU64},
    json,
    testing::{MockHost, scoped_event},
    viewer,
};

#[test]
fn manifest_declares_api_0_0_10_viewer_with_only_selected_resource_permission() {
    let manifest: Manifest = json::decode(include_bytes!("../plugin.json"), MESSAGE_LIMIT).unwrap();
    manifest.validate_extended().unwrap();
    assert_eq!(manifest.id, "studio.document-viewer");
    assert_eq!(manifest.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(manifest.api_version.as_deref(), Some("0.0.10"));
    assert!(manifest.supports_viewer());
    assert_eq!(manifest.entry.as_deref(), Some("plugin.wasm"));
    assert_eq!(manifest.permissions, [Capability::ReadSelectedResource]);
    let spec = manifest.viewer.unwrap();
    assert!(spec.matches(Some("txt"), b"hello"));
    assert!(spec.matches(Some("md"), b"# heading"));
    assert!(!spec.matches(Some("bin"), b"hello"));
    assert!(!spec.matches(None, b"hello"));
}

fn open(
    bytes: &[u8],
    total_size: u64,
    locator: Option<&str>,
) -> Result<ViewerResult, ErrorCode> {
    let mut host = MockHost::default();
    host.insert_blob(Id(21), bytes.to_vec());
    let event = scoped_event(
        7,
        Default::default(),
        HostEvent::ViewerInput {
            input: ViewerInput {
                request_id: Id(11),
                size: WireU64(total_size),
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
fn paginates_utf8_document_forward_and_back_without_guest_state() {
    let doc = (1..=45)
        .map(|i| format!("Line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let raw = doc.as_bytes();
    let p1 = open(raw, raw.len() as u64, None).unwrap();
    assert!(matches!(
        &p1,
        ViewerResult::Display { title, text, locator, previous: None, next: Some(next) }
            if title == "文档查看器" && text.starts_with("Line 1\n") && text.ends_with("\nLine 20")
            && locator == "page-1" && next == "page-2"
    ));
    let p2 = open(raw, raw.len() as u64, Some("page-2")).unwrap();
    assert!(matches!(
        &p2,
        ViewerResult::Display { text, locator, previous: Some(prev), next: Some(next), .. }
            if text.starts_with("Line 21\n") && text.ends_with("\nLine 40")
            && locator == "page-2" && prev == "page-1" && next == "page-3"
    ));
    let p3 = open(raw, raw.len() as u64, Some("page-3")).unwrap();
    assert!(matches!(
        &p3,
        ViewerResult::Display { text, locator, previous: Some(prev), next: None, .. }
            if text.starts_with("Line 41\n") && text.ends_with("\nLine 45")
            && locator == "page-3" && prev == "page-2"
    ));
    assert_eq!(open(raw, raw.len() as u64, Some("page-1")).unwrap(), p1);
}

#[test]
fn partial_initial_read_requests_full_document_and_invalid_inputs_fail_closed() {
    let sample = b"First line\nSecond line";
    let read = open(&sample[..5], sample.len() as u64, None).unwrap();
    assert_eq!(
        read,
        ViewerResult::Read {
            offset: WireU64(0),
            len: sample.len() as u32,
        }
    );
    for bad_locator in ["page-0", "page-01", "page-2", "line-1"] {
        assert_eq!(
            open(sample, sample.len() as u64, Some(bad_locator)),
            Err(ErrorCode::Unsupported)
        );
    }
    assert_eq!(open(b"   \n\t ", 6, None), Err(ErrorCode::Unsupported));
    assert_eq!(open(b"\xff\xfe", 2, None), Err(ErrorCode::InvalidArgument));
    assert_eq!(
        open(sample, MAX_DOC_BYTES + 1, None),
        Err(ErrorCode::Unsupported)
    );
}
