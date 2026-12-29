//! Exercise the desktop worker path without a window, a real profile, an
//! installed user package or a second playback session.
use super::*;
use crate::{
    library,
    profile::{ProfileClient, ProfileWorker},
    ui::culling::{directory_album, selected_directory},
};
use futures::executor::block_on;
use iris_app::{playlist::SourceBrowser, resume::MediaKey};
use iris_base::rt::CancelToken;
use iris_data::{ProfileMode, annotations::MarkHistory};
use iris_plugin_host::{
    Capability, HostSupport,
    culling::{
        ColorLabel, Contribution, Folder, Mark, PhotoColorFilter, PhotoFilter, PhotoRatingFilter,
    },
    grants::{Requester, Scope},
    manifest::ManifestIndex,
    runner::{Mode, PHOTO_COMPARE, Runner},
    session::Session,
};
use std::{
    fs,
    sync::Mutex,
    time::{Duration, Instant},
};

const IMAGE: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../crates/iris-media/tests/clockwise.jpg"
));
const COMMAND: &[u8] = br#"{
    "id":"test.compare","name":"Compare","version":"0.0.1","api_version":"0.0.9",
    "protocol":2,"abi":2,"entry":"plugin.wasm","permissions":["ui_modal","annotations"],
    "commands":[{"id":"photo_compare","title":"Compare"}]
}"#;

fn authorized_for(folder: Folder, annotate: bool) -> (ManifestIndex, Session, Job) {
    let mut index = ManifestIndex::default();
    let owner = index.register(COMMAND).unwrap();
    let mut session = Session::enabled(owner.clone(), folder.scope);
    for purpose in [Use::Compare, Use::Marks] {
        if purpose == Use::Marks && !annotate {
            continue;
        }
        session
            .grant(
                &index,
                Requester::User,
                folder.access(purpose),
                Instant::now() + Duration::from_secs(120),
            )
            .unwrap();
    }
    let support = HostSupport {
        wasm: Runner::supports(Mode::comparison(folder), folder.access(Use::Compare)),
        capabilities: &[Capability::UiModal, Capability::Annotations],
    };
    let entry =
        Contribution::bind(&index, &session, support, &owner, PHOTO_COMPARE, folder).unwrap();
    let active = std::slice::from_mut(&mut session);
    let view = entry.start(&index, active, folder, Use::Compare).unwrap();
    let marks = entry.start(&index, active, folder, Use::Marks).ok();
    assert_eq!(marks.is_some(), annotate);
    let job = Job::new(Arc::new(view), marks.map(Arc::new)).unwrap();
    (index, session, job)
}

async fn recolor(client: &ProfileClient, key: MediaKey, color: ColorLabel) {
    client
        .submit(move |db| {
            let current = db.photo_marks(key).unwrap();
            MarkHistory::default()
                .set(db, current, Mark::Color(Some(color)))
                .unwrap()
        })
        .unwrap()
        .recv()
        .await
        .unwrap();
}

#[test]
fn compare_rate_filter_confirm_and_reopen_after_disabling() {
    exercise(|_, _, folder| async move {
        let (_index, mut session, job) = authorized_for(folder, true);
        (job, move || session.disable())
    });
}

#[cfg(feature = "devtools")]
#[test]
#[ignore = "requires the isolated SDK example from install_culling_fixture"]
fn offline_signed_culling() {
    exercise(|client, root, folder| async move {
        let (display, marks, revoke) =
            crate::ui::plugins::PluginCenter::signed_culling(client, root, folder).await;
        let job = Job::new(Arc::new(display), Some(Arc::new(marks))).unwrap();
        (job, revoke)
    });
}

fn exercise<F, R>(activate: impl FnOnce(ProfileClient, std::path::PathBuf, Folder) -> F)
where
    F: Future<Output = (Job, R)>,
    R: FnOnce(),
{
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let source = root.join("source");
    let output = root.join("copies");
    fs::create_dir(&source).unwrap();
    fs::create_dir(&output).unwrap();
    for leaf in ["a.jpg", "b.jpg", "c.jpg"] {
        fs::write(source.join(leaf), IMAGE).unwrap();
    }
    fs::write(output.join("b.jpg"), b"keep").unwrap();
    block_on(async {
        let worker = ProfileWorker::start(root.clone(), ProfileMode::Normal)
            .await
            .unwrap();
        let client = worker.client();
        let prepared = library::prepare(&client, source.clone(), CancelToken::new())
            .await
            .unwrap();
        let (mut batch, keys) = prepared.publish(&client).await.unwrap();
        let left = keys[1].unwrap();
        let right = keys[2].unwrap();
        let rows = || keys.iter().skip(1).map(|key| key.unwrap());
        let browser = SourceBrowser::new(left.profile, rows()).unwrap();
        let scope = Scope::normal(left.profile.0, 5, 1, 9);
        assert!(selected_directory(&batch, &browser, scope, left).is_none());
        batch.select_media(1).unwrap();
        let folder = selected_directory(&batch, &browser, scope, left).unwrap();
        assert!(selected_directory(&batch, &browser, scope, right).is_none());
        let another = SourceBrowser::new(left.profile, rows()).unwrap();
        assert!(directory_album(&batch, &another, folder).is_none());
        let mut album = directory_album(&batch, &browser, folder).unwrap();
        let (job, revoke) = activate(client.clone(), root.clone(), folder).await;
        let row = album.right();
        assert_eq!(row.media(), right);
        let (_readonly_index, readonly, read) = authorized_for(folder, false);
        let comparison = reference::load(client.clone(), row.clone(), read.clone())
            .await
            .unwrap();
        assert!(comparison.marks.is_none());
        assert!(
            copy::Review::selected(
                client.clone(),
                album.photos(),
                PhotoFilter::default(),
                read.clone()
            )
            .await
            .is_err()
        );
        recolor(&client, right, ColorLabel::Green).await;
        let ready = reference::load(client.clone(), row.clone(), job.clone())
            .await
            .unwrap();
        assert_eq!((ready.image.width, ready.image.height), (8, 16));
        let seen = ready.marks.unwrap();
        let history = Arc::new(Mutex::new(MarkHistory::default()));
        // Even a previously obtained snapshot cannot authorize a write.
        assert!(
            reference::rate(
                client.clone(),
                history.clone(),
                row.clone(),
                comparison.image.revision,
                seen,
                3,
                read,
            )
            .await
            .is_err()
        );
        drop(readonly);
        let interrupted = Job::new(job.display.clone(), job.marks.clone()).unwrap();
        interrupted.stop.cancel();
        assert!(
            reference::rate(
                client.clone(),
                history.clone(),
                row.clone(),
                ready.image.revision,
                seen,
                2,
                interrupted,
            )
            .await
            .is_err()
        );
        assert!(job.check().is_ok());
        album.magnify(true);
        let zoom = album.zoom();
        let (saved, record) = reference::Rating::set(
            client.clone(),
            row.clone(),
            ready.image.revision,
            seen,
            4,
            job.clone(),
        )
        .await
        .unwrap();
        assert!(
            reference::rate(
                client.clone(),
                history,
                row.clone(),
                ready.image.revision,
                seen,
                3,
                job.clone()
            )
            .await
            .is_err()
        );
        assert_eq!(album.right().media(), right);
        assert_eq!(album.saved(&row, saved.media()), Some(true));
        assert_eq!(album.left().media(), left);
        assert_eq!(album.right().media(), keys[3].unwrap());
        assert_eq!(album.zoom(), zoom);
        let next = album.right();
        let record = record.unwrap();
        assert!(!record.redo);
        assert_eq!(record.other, 0);
        assert!(!record.matches(&next));
        // A peer editing a different field must not lose its changes when
        // correcting the previous right photo after auto-advance.
        recolor(&client, right, ColorLabel::Blue).await;
        let undone = record.replay(client.clone(), job.clone()).await.unwrap();
        assert!(undone.redo);
        assert_eq!(undone.other, 4);
        assert_eq!(undone.snapshot.media(), right);
        assert_eq!(undone.snapshot.value().rating(), 0);
        assert_eq!(undone.snapshot.value().color(), Some(ColorLabel::Blue));
        recolor(&client, right, ColorLabel::Green).await;
        let redone = undone.replay(client.clone(), job.clone()).await.unwrap();
        assert!(!redone.redo);
        assert_eq!(redone.snapshot.value().rating(), 4);
        assert_eq!(redone.snapshot.value().color(), Some(ColorLabel::Green));
        assert!(album.current(&next));
        assert_eq!(album.left().media(), left);
        assert_eq!(album.zoom(), zoom);
        let (_, unchanged) = reference::Rating::set(
            client.clone(),
            row.clone(),
            ready.image.revision,
            redone.snapshot,
            4,
            job.clone(),
        )
        .await
        .unwrap();
        assert!(unchanged.is_none());
        let photos = album.photos();
        let full = PhotoFilter::default();
        let bulk = root.join("bulk");
        fs::create_dir(&bulk).unwrap();
        fs::write(bulk.join("b.jpg"), b"existing").unwrap();
        let review = copy::Review::selected(client.clone(), photos.clone(), full, job.clone())
            .await
            .unwrap();
        let plan = review.prepare(bulk.clone(), job.clone()).unwrap();
        assert_eq!(
            plan.names().collect::<Vec<_>>(),
            ["a.jpg", "b.jpg → b (2).jpg", "c.jpg"]
        );
        assert_eq!(bulk.read_dir().unwrap().count(), 1);
        // A name occupied after review must stop the batch. No automatic
        // choice of a fourth unconfirmed name, no writes to the remaining rows.
        fs::write(bulk.join("b (2).jpg"), b"late").unwrap();
        let interruption = plan
            .publish(client.clone(), photos.clone(), full, job.clone())
            .await
            .unwrap();
        assert!(interruption.status.contains("b (2).jpg"));
        assert_eq!(
            interruption.receipt.names(false).collect::<Vec<_>>(),
            [
                "已复制 · a.jpg",
                "在此停止 · b.jpg → b (2).jpg",
                "未开始 · c.jpg"
            ]
        );
        assert_eq!(fs::read(bulk.join("a.jpg")).unwrap(), IMAGE);
        assert_eq!(fs::read(bulk.join("b.jpg")).unwrap(), b"existing");
        assert_eq!(fs::read(bulk.join("b (2).jpg")).unwrap(), b"late");
        assert_eq!(bulk.read_dir().unwrap().count(), 3);
        let retried = interruption
            .retry
            .unwrap()
            .review(client.clone(), photos.clone(), full, job.clone())
            .await
            .unwrap();
        assert_eq!(
            retried.names().collect::<Vec<_>>(),
            ["b.jpg → b (3).jpg", "c.jpg"]
        );
        assert_eq!(bulk.read_dir().unwrap().count(), 3);
        // Cancel the limited retry. A new explicit selection still creates
        // one copy of every match, including a new copy of the first item.
        drop(retried);
        let review = copy::Review::selected(client.clone(), photos.clone(), full, job.clone())
            .await
            .unwrap();
        let plan = review.prepare(bulk.clone(), job.clone()).unwrap();
        assert_eq!(
            plan.names().collect::<Vec<_>>(),
            ["a.jpg → a (2).jpg", "b.jpg → b (3).jpg", "c.jpg"]
        );
        assert_eq!(bulk.read_dir().unwrap().count(), 3);
        plan.publish(client.clone(), photos.clone(), full, job.clone())
            .await
            .unwrap();
        for leaf in ["a (2).jpg", "b (3).jpg", "c.jpg"] {
            assert_eq!(fs::read(bulk.join(leaf)).unwrap(), IMAGE);
        }
        assert_eq!(bulk.read_dir().unwrap().count(), 6);
        let retry_folder = root.join("retry");
        fs::create_dir(&retry_folder).unwrap();
        let review = copy::Review::selected(client.clone(), photos.clone(), full, job.clone())
            .await
            .unwrap();
        let plan = review.prepare(retry_folder.clone(), job.clone()).unwrap();
        fs::write(retry_folder.join("b.jpg"), b"late").unwrap();
        let result = plan
            .publish(client.clone(), photos.clone(), full, job.clone())
            .await
            .unwrap();
        let retry = result
            .retry
            .unwrap()
            .review(client.clone(), photos.clone(), full, job.clone())
            .await
            .unwrap();
        assert_eq!(
            retry.names().collect::<Vec<_>>(),
            ["b.jpg → b (2).jpg", "c.jpg"]
        );
        assert_eq!(retry_folder.read_dir().unwrap().count(), 2);
        let result = retry
            .publish(client.clone(), photos.clone(), full, job.clone())
            .await
            .unwrap();
        assert!(result.retry.is_none());
        assert_eq!(
            result.receipt.names(true).collect::<Vec<_>>(),
            [
                "Copied · a.jpg",
                "Copied · b.jpg → b (2).jpg",
                "Copied · c.jpg",
            ]
        );
        assert_eq!(retry_folder.read_dir().unwrap().count(), 4);
        assert_eq!(fs::read(retry_folder.join("b.jpg")).unwrap(), b"late");
        for leaf in ["a.jpg", "b (2).jpg", "c.jpg"] {
            assert_eq!(fs::read(retry_folder.join(leaf)).unwrap(), IMAGE);
        }
        assert!(!retry_folder.join("a (2).jpg").exists());
        let mut filter = PhotoFilter {
            rating: PhotoRatingFilter::AtLeast(4),
            color: PhotoColorFilter::Label(ColorLabel::Green),
            hide_rejected: true,
        };
        let review = copy::Review::selected(client.clone(), photos.clone(), filter, job.clone())
            .await
            .unwrap();
        let plan = review.prepare(output.clone(), job.clone()).unwrap();
        assert_eq!(plan.names().len(), 1);
        assert!(!output.join("b (2).jpg").exists());
        recolor(&client, right, ColorLabel::Red).await;
        assert!(
            plan.publish(client.clone(), photos.clone(), filter, job.clone())
                .await
                .is_err()
        );
        assert_eq!(output.read_dir().unwrap().count(), 1);

        filter.color = PhotoColorFilter::Any;
        let review = copy::Review::selected(client.clone(), photos.clone(), filter, job.clone())
            .await
            .unwrap();
        let plan = review.prepare(output.clone(), job.clone()).unwrap();
        plan.publish(client.clone(), photos.clone(), filter, job.clone())
            .await
            .unwrap();
        assert_eq!(fs::read(output.join("b.jpg")).unwrap(), b"keep");
        assert_eq!(fs::read(output.join("b (2).jpg")).unwrap(), IMAGE);
        let review = copy::Review::selected(client.clone(), photos.clone(), filter, job.clone())
            .await
            .unwrap();
        let plan = review.prepare(output.clone(), job.clone()).unwrap();
        revoke();
        assert!(job.check().is_err());
        assert!(redone.replay(client.clone(), job.clone()).await.is_err());
        assert!(
            plan.publish(client.clone(), photos.clone(), filter, job)
                .await
                .is_err()
        );
        assert_eq!(output.read_dir().unwrap().count(), 2);

        // A byte-for-byte replacement must not inherit a selection from
        // the previously indexed object, even with a newly authorized session.
        let (_next_index, _next_session, next_job) = authorized_for(folder, true);
        let review = copy::Review::selected(client, photos, filter, next_job.clone())
            .await
            .unwrap();
        fs::rename(source.join("b.jpg"), root.join("previous.jpg")).unwrap();
        fs::write(source.join("b.jpg"), IMAGE).unwrap();
        assert!(review.prepare(output.clone(), next_job).is_err());
        assert_eq!(output.read_dir().unwrap().count(), 2);
        worker.shutdown().unwrap();
        let reopened = ProfileWorker::start(root, ProfileMode::Normal)
            .await
            .unwrap();
        let marks = reopened
            .client()
            .submit(move |db| db.photo_marks(right).unwrap().value())
            .unwrap()
            .recv()
            .await
            .unwrap();
        assert_eq!(marks.rating(), 4);
        assert_eq!(marks.color(), Some(ColorLabel::Red));
        reopened.shutdown().unwrap();
    });
    for leaf in ["a.jpg", "b.jpg", "c.jpg"] {
        assert_eq!(fs::read(source.join(leaf)).unwrap(), IMAGE);
    }
}

#[test]
fn undo_rejects_another_grant_a_peer_round_trip_and_a_replaced_file() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let source = root.join("photos");
    fs::create_dir(&source).unwrap();
    for leaf in ["a.jpg", "b.jpg"] {
        fs::write(source.join(leaf), IMAGE).unwrap();
    }
    block_on(async {
        let worker = ProfileWorker::start(root.clone(), ProfileMode::Normal)
            .await
            .unwrap();
        let client = worker.client();
        let prepared = library::prepare(&client, source.clone(), CancelToken::new())
            .await
            .unwrap();
        let (mut batch, keys) = prepared.publish(&client).await.unwrap();
        let left = keys[1].unwrap();
        let key = keys[2].unwrap();
        let browser = SourceBrowser::new(left.profile, [left, key]).unwrap();
        batch.select_media(1).unwrap();
        let scope = Scope::normal(left.profile.0, 1, 2, 3);
        let folder = selected_directory(&batch, &browser, scope, left).unwrap();
        let album = directory_album(&batch, &browser, folder).unwrap();
        let row = album.right();
        let (_index, _session, job) = authorized_for(folder, true);
        let (_other_index, _other_session, other) = authorized_for(folder, true);
        let target = root.join("target");
        fs::create_dir(&target).unwrap();
        let photos = album.photos();
        let full = PhotoFilter::default();
        let review = copy::Review::selected(client.clone(), photos.clone(), full, job.clone())
            .await
            .unwrap();
        assert!(review.prepare(target.clone(), other.clone()).is_err());
        let review = copy::Review::selected(client.clone(), photos.clone(), full, job.clone())
            .await
            .unwrap();
        let plan = review.prepare(target.clone(), job.clone()).unwrap();
        assert!(
            plan.publish(client.clone(), photos.clone(), full, other.clone())
                .await
                .is_err()
        );
        assert_eq!(target.read_dir().unwrap().count(), 0);
        let review = copy::Review::selected(client.clone(), photos.clone(), full, job.clone())
            .await
            .unwrap();
        let plan = review.prepare(target.clone(), job.clone()).unwrap();
        fs::write(target.join("a.jpg"), b"late").unwrap();
        let conflict = plan
            .publish(client.clone(), photos.clone(), full, job.clone())
            .await
            .unwrap();
        assert_eq!(
            conflict.receipt.names(true).collect::<Vec<_>>(),
            ["Stopped here · a.jpg", "Not started · b.jpg",]
        );
        assert!(
            conflict
                .retry
                .unwrap()
                .review(client.clone(), photos, full, other.clone())
                .await
                .is_err()
        );
        assert_eq!(target.read_dir().unwrap().count(), 1);
        assert_eq!(fs::read(target.join("a.jpg")).unwrap(), b"late");
        let ready = reference::load(client.clone(), row.clone(), job.clone())
            .await
            .unwrap();
        let stamp = ready.image.revision;
        let (first, undo) = reference::Rating::set(
            client.clone(),
            row.clone(),
            stamp,
            ready.marks.unwrap(),
            1,
            job.clone(),
        )
        .await
        .unwrap();
        assert!(undo.unwrap().replay(client.clone(), other).await.is_err());
        let (_, undo) =
            reference::Rating::set(client.clone(), row.clone(), stamp, first, 4, job.clone())
                .await
                .unwrap();
        let peer = client
            .submit(move |db| {
                let mut history = MarkHistory::default();
                let current = db.photo_marks(key).unwrap();
                let changed = history.set(db, current, Mark::Rating(2)).unwrap();
                history.set(db, changed, Mark::Rating(4)).unwrap()
            })
            .unwrap()
            .recv()
            .await
            .unwrap();
        assert!(
            undo.unwrap()
                .replay(client.clone(), job.clone())
                .await
                .is_err()
        );
        let (_, undo) =
            reference::Rating::set(client.clone(), row.clone(), stamp, peer, 5, job.clone())
                .await
                .unwrap();
        fs::rename(row.path(), root.join("original.jpg")).unwrap();
        fs::write(row.path(), IMAGE).unwrap();
        assert!(undo.unwrap().replay(client.clone(), job).await.is_err());
        let current = client
            .submit(move |db| db.photo_marks(key).unwrap())
            .unwrap()
            .recv()
            .await
            .unwrap();
        assert_eq!(current.value().rating(), 5);
        assert_eq!(fs::read(row.path()).unwrap(), IMAGE);
        assert_eq!(fs::read(root.join("original.jpg")).unwrap(), IMAGE);
        worker.shutdown().unwrap();
    });
}
