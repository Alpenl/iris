//! Join the actual picker snapshot, writer requests and offline publisher.
//! All source images, drafts and export directories belong to this test.
use super::*;
use crate::{
    startup::Mode,
    ui::feedback::{diagnostics, flow},
};
use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};
use iris_app::diagnostics::{Channel, Fault, Status};
use std::sync::Arc;

fn screenshot(pixels: [u8; 12]) -> Vec<u8> {
    let mut bytes = Vec::new();
    PngEncoder::new(&mut bytes)
        .write_image(&pixels, 3, 1, ExtendedColorType::Rgba8)
        .unwrap();
    bytes.extend_from_slice(b"synthetic-unseen-tail");
    // Two decodable files with the same dimensions and file length.
    assert!(bytes.len() < 512);
    bytes.resize(512, 0);
    bytes
}

#[test]
fn cancelled_restore_and_picker_retry_keep_the_review_even_after_a_valid_image_swap() {
    use Command::{Back, Cancel, Copy, Delete, Export, Replace, Restore, Retry, ShowDraft};
    let input = tempfile::tempdir().unwrap();
    let folder = tempfile::tempdir().unwrap();
    let source = input.path().join("synthetic-private-filename.png");
    let original = screenshot([1, 2, 3, 0, 255, 0, 0, 128, 11, 22, 33, 255]);
    let other = screenshot([63, 62, 61, 255, 21, 22, 23, 255, 77, 12, 9, 255]);
    fs::write(&source, &original).unwrap();
    let selected = picture::read(&source, &CancelToken::new()).unwrap().mount();
    assert_eq!(
        selected.image.as_bytes(0).unwrap(),
        &[255, 255, 255, 255, 127, 127, 255, 255, 33, 22, 11, 255]
    );
    let mut owner = diagnostics(Mode::Normal);
    owner.record_error(Fault::Surface);
    let author = "  播放暂停后画面变化 🎬  ";
    let mut details = iris_app::feedback::FeedbackDetails::default();
    assert!(details.attach_email("test@example.invalid"));
    details.environment = true;
    let mut report = FeedbackPreview::with_details(author, &details, &owner, false).unwrap();
    assert!(report.include_errors(&owner));
    let review = Arc::new(export::Review::new(report, Some(selected.png.clone())));
    let expected = &format!(
        "{author}\n\n联系邮箱\ntest@example.invalid\n\n版本与平台\nIris {} · {}\n\n本机错误摘要\nvideo surface 1\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS
    );
    assert_eq!(review.text(), expected);

    let root = tempfile::tempdir().unwrap();
    let open = || {
        block_on(ProfileWorker::start(
            root.path().into(),
            ProfileMode::Normal,
        ))
        .unwrap()
    };
    let writer = open();
    let client = writer.client();
    let first = run(&client, Request::Read(None));
    run(
        &client,
        Request::Replace(first.revision(), Some("较早的草稿".into())),
    );
    let mut drafts = Drafts::default();
    let known = run(&client, drafts.request(Retry, None).unwrap());
    assert_eq!(drafts.accept(known, Retry, false), Ok(Storage::Written));
    let actions =
        |page, storage, busy| flow::choices(page, storage, true, true, false, busy, &details);
    assert_eq!(
        actions(Page::Review, drafts.storage(), false),
        [Back, Copy, ShowDraft, Export]
    );
    let old = run(
        &client,
        drafts.request(ShowDraft, review.feedback()).unwrap(),
    );
    assert_eq!(drafts.accept(old, ShowDraft, false), Ok(Storage::Reviewed));
    assert_eq!(
        actions(Page::Draft, drafts.storage(), false),
        [Back, Delete, Restore]
    );
    let restore = drafts.request(Restore, None).unwrap();
    let guard = CancelToken::new();
    let job = Job {
        token: guard.clone(),
        command: Restore,
    };
    assert_eq!(actions(Page::Draft, drafts.storage(), true), [Cancel]);
    drop(job);
    assert!(matches!(
        finish(queue(&client, restore, guard)),
        Err(DbError::Stale)
    ));
    assert_eq!(drafts.shown(), Some("较早的草稿"));
    assert_eq!(review.text(), expected);
    assert_eq!(
        actions(Page::Review, drafts.storage(), false),
        [Back, Copy, Replace, Export]
    );

    // Replace the source *after* authorizing this exact text and picture.
    // Cancellation invalidates this operation even if the review stays live.
    let pending = review.for_picker(&owner).unwrap();
    let guard = CancelToken::new();
    let job = Job {
        token: guard.clone(),
        command: Export,
    };
    let backup = input.path().join("original.png");
    fs::rename(&source, &backup).unwrap();
    fs::write(&source, &other).unwrap();
    let replacement = picture::read(&source, &CancelToken::new()).unwrap().mount();
    assert_ne!(replacement.png, selected.png);
    drop(job);
    assert_eq!(
        pending.upgrade().unwrap().save(folder.path(), &guard),
        Err(export::SaveError::Cancelled)
    );
    assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 0);
    let retry = review.for_picker(&owner).unwrap();
    retry
        .upgrade()
        .unwrap()
        .save(folder.path(), &CancelToken::new())
        .unwrap();
    let target = folder.path().join("iris-feedback.zip");
    let bundle = fs::read(&target).unwrap();
    selected.assert_export(&bundle, expected);
    for denied in [
        b"synthetic-private-filename".as_slice(),
        b"synthetic-unseen-tail",
        replacement.png.as_ref(),
    ] {
        assert!(!bundle.windows(denied.len()).any(|s| s == denied));
    }
    assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 1);
    assert_eq!(fs::read(&source).unwrap(), other);
    assert_eq!(fs::read(&backup).unwrap(), original);
    for channel in [Channel::Usage, Channel::Errors] {
        assert_eq!(owner.status(channel), Status::Unavailable);
        assert!(owner.preview(channel, |_| panic!()).is_none());
    }

    // A manual replacement may store only the authored line. A restart
    // cannot bring back the image, error ticket or authority of either picker.
    let saved = run(&client, drafts.request(Replace, review.feedback()).unwrap());
    assert_eq!(saved.text(), Some(author));
    let png = Arc::downgrade(&selected.png);
    owner.close();
    drop(review);
    drop(selected);
    assert!(png.upgrade().is_none());
    assert!(pending.upgrade().is_none() && retry.upgrade().is_none());
    writer.shutdown().unwrap();
    let reopened = open();
    let fresh = reopened.client();
    assert!(matches!(
        finish(queue(
            &fresh,
            Request::Read(Some(saved.revision())),
            CancelToken::new()
        )),
        Err(DbError::Conflict)
    ));
    let mut drafts = Drafts::default();
    let found = run(&fresh, drafts.request(Retry, None).unwrap());
    assert_eq!(drafts.accept(found, Retry, false), Ok(Storage::Written));
    assert!(drafts.request(Restore, None).is_none());
    let shown = run(&fresh, drafts.request(ShowDraft, None).unwrap());
    assert_eq!(
        drafts.accept(shown, ShowDraft, false),
        Ok(Storage::Reviewed)
    );
    let read = run(&fresh, drafts.request(Restore, None).unwrap());
    assert_eq!(drafts.accept(read, Restore, false), Ok(Storage::Reviewed));
    assert_eq!(drafts.shown(), Some(author));
    let fresh_owner = diagnostics(Mode::Normal);
    let restored = FeedbackPreview::new(drafts.shown().unwrap(), &fresh_owner).unwrap();
    export::Review::new(restored, None)
        .save(folder.path(), &CancelToken::new())
        .unwrap();
    assert_eq!(
        fs::read(folder.path().join("iris-feedback.txt")).unwrap(),
        author.as_bytes()
    );
    assert_eq!(fs::read(&target).unwrap(), bundle);
    assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 2);
    reopened.shutdown().unwrap();
}
