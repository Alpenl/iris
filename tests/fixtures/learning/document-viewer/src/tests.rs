use super::*;
use iris_plugin_sdk::{
    api::v2::{Capability, HostCommand, HostEvent, Id, MESSAGE_LIMIT, Manifest, WireU64},
    json,
    testing::{MockHost, scoped_event},
    viewer,
};

#[test]
fn manifest_declares_api_0_0_10_pdf_viewer_with_only_selected_resource_permission() {
    let manifest: Manifest = json::decode(include_bytes!("../plugin.json"), MESSAGE_LIMIT).unwrap();
    manifest.validate_extended().unwrap();
    assert_eq!(manifest.id, "studio.document-viewer");
    assert_eq!(manifest.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(manifest.api_version.as_deref(), Some("0.0.10"));
    assert!(manifest.supports_viewer());
    assert_eq!(manifest.entry.as_deref(), Some("plugin.wasm"));
    assert_eq!(manifest.permissions, [Capability::ReadSelectedResource]);
    let spec = manifest.viewer.unwrap();
    assert_eq!(spec.experiment, 1);
    assert_eq!(spec.extensions, ["pdf"]);
    assert_eq!(spec.magic_hex.as_deref(), Some("255044462d"));
    assert!(spec.matches(Some("pdf"), b"%PDF-1.7\n"));
    assert!(spec.matches(None, b"%PDF-2.0\n"));
    assert!(!spec.matches(Some("pdf"), b"not a pdf"));
    assert!(!spec.matches(Some("txt"), b"hello"));
    assert!(!spec.matches(None, b"%PDF"));
}

fn open(bytes: &[u8], total_size: u64, locator: Option<&str>) -> Result<ViewerResult, ErrorCode> {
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
fn validates_pdf_1_and_2_headers_up_to_64_mib_without_guest_state() {
    for (header, expected_version) in [
        (&b"%PDF-1.4\nbody"[..], "1.4"),
        (&b"%PDF-1.7\r\n%binary"[..], "1.7"),
        (&b"%PDF-2.0"[..], "2.0"),
    ] {
        let displayed = open(header, header.len() as u64, None).unwrap();
        assert_eq!(
            displayed,
            ViewerResult::Display {
                title: "PDF 文档".into(),
                text: format!(
                    "format=pdf\nversion={expected_version}\nsize_bytes={}",
                    header.len()
                ),
                locator: "pdf-document".into(),
                previous: None,
                next: None,
            }
        );
        assert_eq!(
            open(header, header.len() as u64, Some("pdf-document")).unwrap(),
            displayed
        );
    }

    // Large PDF (exact 64 MiB boundary) validates from the initial block alone.
    let head = b"%PDF-1.7\n%large-body";
    let large = open(head, MAX_PDF_BYTES, None).unwrap();
    assert!(matches!(
        large,
        ViewerResult::Display { ref text, ref locator, previous: None, next: None, .. }
            if text == &format!("format=pdf\nversion=1.7\nsize_bytes={MAX_PDF_BYTES}")
            && locator == "pdf-document"
    ));
}

#[test]
fn partial_initial_read_requests_header_and_invalid_pdfs_fail_closed() {
    let sample = b"%PDF-1.7\n%body";
    let read = open(&sample[..5], sample.len() as u64, None).unwrap();
    assert_eq!(
        read,
        ViewerResult::Read {
            offset: WireU64(0),
            len: sample.len() as u32,
        }
    );

    assert_eq!(
        open(sample, sample.len() as u64, Some("page-1")),
        Err(ErrorCode::Unsupported)
    );
    assert_eq!(
        open(sample, MAX_PDF_BYTES + 1, None),
        Err(ErrorCode::Unsupported)
    );
    assert_eq!(open(b"%PDF-1.", 7, None), Err(ErrorCode::Unsupported));
    assert_eq!(
        open(b"PK\x03\x04pptx-zip", 12, None),
        Err(ErrorCode::Unsupported)
    );
    for bad_version in [
        &b"%PDF-0.9\n"[..],
        &b"%PDF-3.0\n"[..],
        &b"%PDF-1.x\n"[..],
        &b"%PDF-1.70"[..],
        &b"%PDF-1,4\n"[..],
    ] {
        assert_eq!(
            open(bad_version, bad_version.len() as u64, None),
            Err(ErrorCode::InvalidArgument),
            "expected InvalidArgument for {bad_version:?}"
        );
    }
}
