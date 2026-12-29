use super::*;
use crate::resources::ReadSource;
use std::time::Duration;

const ID: ResourceId = ResourceId {
    profile: 1,
    account: 2,
    source: 3,
    object: 4,
    revision: 5,
    representation: 6,
};

fn expires() -> Instant {
    Instant::now() + Duration::from_secs(60)
}

fn source(id: ResourceId) -> ReadSource {
    ReadSource::from_bytes(id, Arc::from(M0_PDF))
}

fn view(source: &ReadSource) -> DocumentView {
    let grant = source
        .grant(ReadPurpose::Open, 0..M0_PDF.len() as u64, expires())
        .unwrap();
    DocumentView::open(grant).unwrap()
}

/// Navigation-only renderer double, never used to claim that a PDF decoded.
fn page(number: u32) -> RenderedPage {
    RenderedPage {
        page: number,
        count: 80,
        width: 1,
        height: 1,
        bgra: vec![0, 0, 0, 255],
        text: PageText::Extracted(format!("Page {number}")),
    }
}

#[test]
fn independent_views_reject_each_others_pages_and_lose_access_on_revision_change() {
    let origin = source(ID);
    let mut left = view(&origin);
    let mut right = view(&origin);
    let third = left.request(PageTarget::Number(3)).unwrap();
    let last = right.request(PageTarget::Number(80)).unwrap();
    assert_eq!(
        left.commit(last.finish(Ok(page(80)))),
        Err(DocumentError::Stale)
    );
    left.commit(third.finish(Ok(page(3)))).unwrap();
    let last = right.request(PageTarget::Number(80)).unwrap();
    right.commit(last.finish(Ok(page(80)))).unwrap();
    assert_eq!(left.page().unwrap().page, 3);
    assert_eq!(
        right.page().unwrap().text,
        PageText::Extracted("Page 80".into())
    );
    let pending = left.request(PageTarget::Next).unwrap();
    let ready = right
        .request(PageTarget::Previous)
        .unwrap()
        .finish(Ok(page(79)));
    origin.revoke_all();
    assert!(pending.read_at(0, 5).is_err());
    assert!(left.page().is_none() && right.page().is_none());
    assert!(right.commit(ready).is_err());
    let mut updated = view(&source(ResourceId { revision: 6, ..ID }));
    assert_eq!(
        updated.commit(pending.finish(Ok(page(4)))),
        Err(DocumentError::Stale)
    );
}

#[test]
fn failed_or_late_render_keeps_the_last_complete_page_and_text() {
    let mut view = view(&source(ID));
    let first = view.request(PageTarget::First).unwrap();
    view.commit(first.finish(Ok(page(1)))).unwrap();
    let late = view.request(PageTarget::Next).unwrap();
    let current = view.request(PageTarget::Last).unwrap();
    assert!(late.read_at(0, 5).is_err());
    assert_eq!(
        view.commit(late.finish(Ok(page(2)))),
        Err(DocumentError::Stale)
    );
    assert_eq!(
        view.commit(current.finish(Err(DocumentError::Render))),
        Err(DocumentError::Render)
    );
    for bad in [
        page(2),
        RenderedPage {
            count: 81,
            ..page(80)
        },
        RenderedPage {
            width: 0,
            ..page(80)
        },
        RenderedPage {
            height: u32::MAX,
            ..page(80)
        },
        RenderedPage {
            bgra: vec![0; 3],
            ..page(80)
        },
    ] {
        let request = view.request(PageTarget::Last).unwrap();
        assert!(view.commit(request.finish(Ok(bad))).is_err());
        assert_eq!(view.page().unwrap().page, 1);
        assert_eq!(
            view.page().unwrap().text,
            PageText::Extracted("Page 1".into())
        );
    }
    assert!(view.request(PageTarget::Previous).is_err());
    assert!(view.request(PageTarget::Number(81)).is_err());
    let next = view.request(PageTarget::Next).unwrap();
    view.commit(next.finish(Ok(page(2)))).unwrap();
    assert_eq!(view.page().unwrap().page, 2);
}

// Exact bytes read from the extensionless OPAQUE object in scripts/test_webdav_probe.py.
// Keep the xref whitespace. Its 72-dpi pdftoppm output is green then red on each row.
const M0_PDF: &[u8] = concat!(
    "%PDF-1.4\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\n",
    "endobj\n2 0 obj\n<< /Type /Pages /Count 1 /Kids [3 0 R] >>\n",
    "endobj\n3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 8 4] /Resources << >> /Contents 4 0 R >>\n",
    "endobj\n4 0 obj\n<< /Length 44 >>\n",
    "stream\n0 1 0 rg 0 0 4 4 re f\n1 0 0 rg 4 0 4 4 re f\n",
    "endstream\nendobj\nxref\n",
    "0 5\n0000000000 65535 f \n0000000009 00000 n \n",
    "0000000058 00000 n \n0000000115 00000 n \n0000000215 00000 n \n",
    "trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n",
    "308\n%%EOF\n",
).as_bytes();

#[test]
fn m0_opaque_pdf_input_and_observed_page_pixels_survive_the_round_trip() {
    let mut view = view(&source(ID));
    let request = view.request(PageTarget::First).unwrap();
    assert_eq!(request.read_at(1, 3).unwrap(), b"PDF");
    assert_eq!(request.read_all().unwrap(), M0_PDF);
    let row = [[0, 255, 0, 255].repeat(4), [0, 0, 255, 255].repeat(4)].concat();
    let rendered = RenderedPage {
        page: 1,
        count: 1,
        width: 8,
        height: 4,
        bgra: row.repeat(4),
        text: PageText::Unavailable,
    };
    view.commit(request.finish(Ok(rendered))).unwrap();
    let visible = view.page().unwrap();
    assert_eq!(visible.count, 1);
    assert_eq!(visible.text, PageText::Unavailable);
    assert!(
        visible
            .bgra
            .as_chunks::<32>()
            .0
            .iter()
            .all(|pixels| pixels.as_slice() == row)
    );
    assert!(view.request(PageTarget::Next).is_err());
}

#[test]
fn selected_file_replacement_invalidates_both_views_and_cached_results() {
    use iris_base::fs_util::{FileStamp, atomic_write};
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("untitled");
    atomic_write(&path, M0_PDF).unwrap();
    let original = FileStamp::read(&path).unwrap().unwrap();
    let local = LocalPdf::load(ID, &path, original).unwrap();
    let mut left = local.open_view(expires()).unwrap();
    let mut right = local.open_view(expires()).unwrap();
    let first = right.request(PageTarget::First).unwrap();
    right.commit(first.finish(Ok(page(1)))).unwrap();
    let old = left.request(PageTarget::First).unwrap();
    let mut updated = M0_PDF.to_vec();
    updated[7] = b'5';
    atomic_write(&path, updated).unwrap();
    assert!(old.read_at(0, 5).is_err());
    assert!(left.commit(old.finish(Ok(page(1)))).is_err());
    assert!(right.page().is_none());
    assert!(right.request(PageTarget::First).is_err());
    assert!(LocalPdf::load(ID, &path, original).is_err());
    let next = FileStamp::read(&path).unwrap().unwrap();
    let updated = LocalPdf::load(ResourceId { revision: 6, ..ID }, &path, next).unwrap();
    assert_eq!(updated.open_view(expires()).unwrap().identity().revision, 6);
}

#[test]
fn only_the_selected_open_grant_can_supply_pdf_bytes() {
    let source = source(ID);
    for (purpose, end) in [
        (ReadPurpose::Open, 5),
        (ReadPurpose::Preview, M0_PDF.len() as u64),
        (ReadPurpose::Download, M0_PDF.len() as u64),
    ] {
        let reader = source.grant(purpose, 0..end, expires()).unwrap();
        assert!(matches!(
            DocumentView::open(reader),
            Err(DocumentError::Read(ReadError::Denied))
        ));
    }
    // A presentation without a converter must never be sent to the PDF renderer.
    let slide = ReadSource::from_bytes(ID, Arc::from(&b"PK\x03\x04"[..]));
    let reader = slide.grant(ReadPurpose::Open, 0..4, expires()).unwrap();
    assert!(matches!(
        DocumentView::open(reader),
        Err(DocumentError::NotPdf)
    ));
}

#[test]
fn closing_one_reader_stops_its_work_and_leaves_the_other_usable() {
    let source = source(ID);
    let mut left = view(&source);
    let mut right = view(&source);
    let old = left.request(PageTarget::First).unwrap();
    let live = right.request(PageTarget::First).unwrap();
    drop(left);
    assert!(old.read_at(0, 5).is_err());
    assert_eq!(live.read_at(0, 5).unwrap(), b"%PDF-");
}

#[test]
fn geometry_and_semantics_are_bounded_independently() {
    assert_eq!(raster_size(16., 9.), Ok((2048, 1152)));
    assert_eq!(raster_size(1., f64::MAX), Ok((1, 2048)));
    for bad in [0., -1., f64::INFINITY, f64::NAN] {
        assert!(raster_size(bad, 1.).is_err());
        assert!(raster_size(1., bad).is_err());
    }
    let mut view = view(&source(ID));
    for (input, expected) in [
        (
            "中文\nText\0\u{202e}".into(),
            PageText::Extracted("中文\nText".into()),
        ),
        (
            "x".repeat(crate::resources::MAX_READ_BYTES + 1),
            PageText::Unavailable,
        ),
    ] {
        let first = view.request(PageTarget::First).unwrap();
        let page = RenderedPage {
            text: PageText::Extracted(input),
            ..page(1)
        };
        view.commit(first.finish(Ok(page))).unwrap();
        assert_eq!(view.page().unwrap().text, expected);
    }
}

#[test]
fn manual_jump_supersedes_the_timer_and_the_last_visible_page_pauses() {
    let mut view = view(&source(ID));
    let target = view.request(PageTarget::Number(79)).unwrap();
    view.commit(target.finish(Ok(page(79)))).unwrap();
    let now = Instant::now();
    assert!(view.play(now).unwrap().is_none());
    for seconds in [5, 10, 15, 30, 3] {
        assert_eq!(view.next_turn(), Some(now + Duration::from_secs(seconds)));
        view.cycle_interval(now);
    }
    assert!(view.tick(now).unwrap().is_none());
    let next = view.tick(now + view.interval()).unwrap().unwrap();
    assert_eq!(next.page(), 80);
    assert!(view.next_turn().is_none());
    view.commit(next.finish(Ok(page(80)))).unwrap();
    assert!(!view.playing());
    let replay = view.play(now).unwrap().unwrap();
    assert_eq!(replay.page(), 1);
    let manual = view.request(PageTarget::Number(3)).unwrap();
    assert!(!view.playing());
    assert_eq!(
        view.commit(replay.finish(Ok(page(1)))),
        Err(DocumentError::Stale)
    );
    view.commit(manual.finish(Ok(page(3)))).unwrap();
    assert_eq!(view.page().unwrap().page, 3);
}

#[test]
fn dropped_jobs_and_undeliverable_results_leave_a_retryable_view() {
    let mut view = view(&source(ID));
    let job = view.request(PageTarget::First).unwrap();
    assert!(view.loading());
    drop(job);
    assert!(!view.loading());
    let retry = view.request(PageTarget::First).unwrap();
    let finished = retry.finish(Ok(page(1)));
    assert!(view.loading());
    drop(finished);
    assert!(!view.loading());
    let next = view.request(PageTarget::Number(3)).unwrap();
    view.commit(next.finish(Ok(page(3)))).unwrap();
    assert_eq!(view.page().unwrap().page, 3);
}
