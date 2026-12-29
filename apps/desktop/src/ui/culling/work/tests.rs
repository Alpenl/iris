//! Exercise the desktop worker path without a window, a real profile, an
//! installed user package or a second playback session.
use super::*;
use crate::{
    library,
    profile::{ProfileClient, ProfileWorker},
};
use futures::executor::block_on;
use iris_app::resume::MediaKey;
use iris_base::rt::CancelToken;
use iris_data::{ProfileMode, annotations::MarkHistory};
use iris_plugin_host::{
    Capability, HostSupport,
    culling::{
        Album, ColorLabel, Contribution, Folder, Mark, PhotoColorFilter, PhotoFilter,
        PhotoRatingFilter,
    },
    grants::{Requester, Scope},
    manifest::ManifestIndex,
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
    "commands":[{"id":"compare","title":"Compare"}]
}"#;

fn authorized(media: MediaKey) -> (ManifestIndex, Session, Job) {
    let folder = Folder {
        scope: Scope::normal(media.profile.0, 1, 1, 19),
        source: 7,
        revision: 1,
        left: media,
    };
    let mut index = ManifestIndex::default();
    let owner = index.register(COMMAND).unwrap();
    let mut session = Session::enabled(owner.clone(), folder.scope);
    for purpose in [Use::Compare, Use::Marks] {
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
        wasm: true,
        capabilities: &[Capability::UiModal, Capability::Annotations],
    };
    let entry = Contribution::bind(&index, &session, support, &owner, "compare", folder).unwrap();
    let active = std::slice::from_mut(&mut session);
    let view = entry.start(&index, active, folder, Use::Compare).unwrap();
    let marks = entry.start(&index, active, folder, Use::Marks).unwrap();
    let job = Job::new(Arc::new(view), Some(Arc::new(marks))).unwrap();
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
        let (batch, keys) = prepared.publish(&client).await.unwrap();
        let left = keys[1].unwrap();
        let right = keys[2].unwrap();
        let rows = batch
            .items()
            .iter()
            .zip(&keys)
            .skip(1)
            .map(|(item, key)| (key.unwrap(), item.path().unwrap().to_owned()));
        let mut album = Album::new(&source, left, rows).unwrap();
        let (_index, mut session, job) = authorized(left);
        let row = album.right();
        assert_eq!(row.media(), right);
        recolor(&client, right, ColorLabel::Green).await;
        let ready = reference::load(client.clone(), row.clone(), job.clone())
            .await
            .unwrap();
        assert_eq!((ready.image.width, ready.image.height), (8, 16));
        let seen = ready.marks.unwrap();
        let history = Arc::new(Mutex::new(MarkHistory::default()));
        let saved = reference::rate(
            client.clone(),
            history.clone(),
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
        let photos = album.photos();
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
        session.disable();
        assert!(job.check().is_err());
        assert!(
            plan.publish(client.clone(), photos.clone(), filter, job)
                .await
                .is_err()
        );
        assert_eq!(output.read_dir().unwrap().count(), 2);

        // A byte-for-byte replacement must not inherit a selection from
        // the previously indexed object, even with a newly authorized session.
        let (_next_index, _next_session, next_job) = authorized(left);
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
