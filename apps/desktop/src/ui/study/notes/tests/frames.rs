//! The ordinary note flow has no extension identity or network dependency.
use super::super::frames::{Decoded, Location};
use super::{CancelToken, DbError, Edit, Reply, Request, call, destination, source};
use iris_app::resources::{ReadPurpose, ReadSource, ResourceId, archive::Archive};
use iris_data::{Profile, ProfileMode, annotations::Draft, db::Database};
use std::{
    fs,
    io::Cursor,
    sync::Arc,
    time::{Duration, Instant},
};

fn image(width: u32) -> (String, Vec<u8>) {
    let bitmap = image::RgbImage::from_pixel(width, 7, image::Rgb([219, 70, 13]));
    let mut encoded = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(bitmap)
        .write_to(&mut encoded, image::ImageFormat::Jpeg)
        .unwrap();
    let bytes = encoded.into_inner();
    let hash = iris_base::fs_util::new_file::content_sha256(&bytes);
    (iris_base::text::hex_encode(&hash), bytes)
}

fn read(db: &mut Database<'_>, at: Location) -> image::RgbaImage {
    let Reply::Frame(received, Decoded::Image(image)) = call(db, Request::Frame(at)).unwrap()
    else {
        panic!("expected a verified saved frame")
    };
    assert!(received == at);
    image
}

#[test]
fn reopened_frames_keep_occurrences_and_the_zip_keeps_exact_assets_after_editing() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let (a, first) = image(13);
    let (b, second) = image(17);
    let stem = "f".repeat(64);
    let tail = format!(
        "\r\n[片段](#t=1257&media={stem})\r\n> 字幕与转写摘录\r\n![左](attachment:{a}) ![右](attachment:{b})\r\n    ![原样](attachment:{b})\r\n![重复](attachment:{a})"
    );
    let mut draft = Draft::import(&db, &stem, format!("开场{tail}"), None).unwrap();
    draft.attach(&db, &a, &first).unwrap();
    draft.attach(&db, &b, &second).unwrap();
    let saved = draft.save(&mut db).unwrap();
    let old = (db.profile_id(), db.session_id());
    drop(db);
    drop(profile);

    let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let Reply::Loaded(list) = call(&mut db, Request::List("字幕".into())).unwrap() else {
        panic!()
    };
    let doc = list.document.unwrap();
    assert_eq!(doc.links[0].1.position_ms, 1257);
    assert_eq!(doc.frames.len(), 3);
    let start = Location::first(&doc, None, None).unwrap();
    let right = start.adjacent(&doc, true).unwrap();
    let repeated = right.adjacent(&doc, true).unwrap();
    assert_eq!(start.current(&doc).unwrap().line, 3);
    assert_eq!(right.current(&doc).unwrap().line, 3);
    assert_eq!(repeated.current(&doc).unwrap().line, 5);
    assert!(Location::first(&doc, Some(right), Some(3)) == Some(right));
    assert!(Location::first(&doc, Some(right), Some(4)).is_none());
    assert!(Location::first(&doc, Some(right), Some(5)) == Some(repeated));
    assert!(repeated.adjacent(&doc, true) == Some(start));
    assert!(start.adjacent(&doc, false) == Some(repeated));
    assert!(matches!(
        source::run(&mut db, old, &CancelToken::new(), Request::Frame(start)),
        Err(DbError::Stale)
    ));
    let owner = (db.profile_id(), db.session_id());
    let cancelled = CancelToken::new();
    cancelled.cancel();
    assert!(matches!(
        source::run(&mut db, owner, &cancelled, Request::Frame(start)),
        Err(DbError::Stale)
    ));
    assert!(matches!(
        call(
            &mut db,
            Request::Frame(Location {
                index: usize::MAX,
                ..start
            })
        ),
        Err(DbError::Invalid)
    ));
    let pixels = read(&mut db, start);
    assert_eq!(pixels.dimensions(), (13, 7));
    let [blue, _, red, alpha] = pixels.get_pixel(0, 0).0;
    assert!(red > blue && alpha == 255);
    assert_eq!(read(&mut db, right).dimensions(), (17, 7));
    assert_eq!(read(&mut db, repeated), pixels);
    assert_eq!(
        db.note(saved.id()).unwrap().revision(),
        doc.selection.revision
    );

    let Reply::Saved(updated) = call(
        &mut db,
        Request::Write(Edit::Line(doc.selection, 0), "新标题".into()),
    )
    .unwrap() else {
        panic!()
    };
    assert!(start.current(&updated).is_none());
    assert!(matches!(
        call(&mut db, Request::Frame(right)),
        Err(DbError::Conflict)
    ));
    assert!(matches!(
        call(&mut db, Request::Frame(repeated)),
        Err(DbError::Conflict)
    ));
    let selected = Location::first(&updated, Some(right), None).unwrap();
    assert_eq!(selected.index, 0);
    assert_eq!(read(&mut db, selected), pixels);
    let path = root.join("frames.zip");
    let dest = source::review(
        &db,
        owner,
        &CancelToken::new(),
        updated.selection,
        destination(path.clone()).unwrap(),
    )
    .unwrap();
    assert!(
        matches!(call(&mut db,Request::Export(updated.selection,dest)), Ok(Reply::Exported(issues)) if issues.is_empty())
    );

    let source = ReadSource::from_bytes(
        ResourceId {
            profile: owner.0,
            account: 0,
            source: 1,
            object: 1,
            revision: updated.selection.revision,
            representation: 1,
        },
        Arc::from(fs::read(path).unwrap()),
    );
    let grant = source
        .grant(
            ReadPurpose::Open,
            0..source.size(),
            Instant::now() + Duration::from_secs(10),
        )
        .unwrap();
    let archive = Archive::open(grant).unwrap();
    let entries = archive.entries().unwrap();
    assert_eq!(entries.len(), 5);
    let get = |name: &str| {
        let i = entries.iter().position(|item| item.name == name).unwrap();
        archive.read(i, 1 << 20).unwrap()
    };
    assert_eq!(get(&format!("attachments/{a}.jpg")), first);
    assert_eq!(get(&format!("attachments/{b}.jpg")), second);
    assert_eq!(get("original.md"), format!("新标题{tail}").as_bytes());
    let portable = String::from_utf8(get("note.md")).unwrap();
    assert_eq!(portable.matches(&format!("attachments/{a}.jpg")).count(), 2);
    assert_eq!(portable.matches(&format!("attachments/{b}.jpg")).count(), 1);
    assert!(portable.contains(&format!("    ![原样](attachment:{b})")));
    assert!(portable.contains(&format!("[片段](#t=1257&media={stem})\r\n> 字幕与转写摘录")));
    let summary: serde_json::Value = serde_json::from_slice(&get("note.json")).unwrap();
    assert_eq!(summary["frames"].as_array().unwrap().len(), 2);
    assert!(summary["issues"].as_array().unwrap().is_empty());
}
