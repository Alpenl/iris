use super::{controls::Field, *};
use crate::{profile::ProfileWorker, ui::kit::Change};
use futures::executor::block_on;
use iris_app::{
    LocalBatch, LocalInput,
    resume::{ContentId, ContentRevision, ProfileId},
};
use iris_data::{ProfileMode, annotations::MarkHistory};
use iris_plugin_host::culling::{ColorLabel, Mark};

#[test]
fn cycles_preserve_the_other_fields_and_show_the_current_choice_in_both_languages() {
    let zh = Appearance::default();
    let mut en = zh;
    en.apply(Change::Language);
    for (field, count) in [(Field::Rating, 7), (Field::Color, 9), (Field::Rejection, 3)] {
        let start = Criteria {
            rating: PhotoRatingFilter::Exact(4),
            color: PhotoColorFilter::Label(ColorLabel::Orange),
            rejected: Some(true),
        };
        let mut choice = start;
        let mut chinese = HashSet::new();
        let mut english = HashSet::new();
        for _ in 0..count {
            assert!(chinese.insert(field.value(choice, zh)));
            assert!(english.insert(field.value(choice, en)));
            choice = field.next(choice);
        }
        assert_eq!(choice, start);
        assert!(chinese.contains(&None) && english.contains(&None));
    }
}

#[test]
fn ordinary_profile_filters_both_occurrences_and_rechecks_after_reject_undo_redo_and_reopen() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    block_on(async {
        let worker = ProfileWorker::start(root.clone(), ProfileMode::Normal)
            .await
            .unwrap();
        let client = worker.client();
        let key = MediaKey {
            profile: ProfileId(client.profile_id()),
            content: ContentId(9),
            revision: ContentRevision(1),
        };
        let other_cut = MediaKey {
            revision: ContentRevision(2),
            ..key
        };
        let batch = LocalBatch::route([
            LocalInput::Directory {
                path: root.clone(),
                truncated: false,
            },
            LocalInput::Listed(root.join("one.jpg")),
            LocalInput::Listed(root.join("another.jpg")),
            LocalInput::Listed(root.join("clip.mp4")),
            LocalInput::Listed(root.join("one.jpg")),
        ]);
        let browser = SourceBrowser::new(key.profile, [key, other_cut, key, key]).unwrap();
        let source = local::Source::new(&browser, client.session_id());
        let mut rows = Rows::default();
        rows.replace(
            local::source(&batch, &browser).unwrap().rows,
            Some(1),
            false,
            0.,
        )
        .unwrap();
        assert!(rows.select(3));
        let photos = candidates(&rows, source, &browser).unwrap();
        assert_eq!(photos, [(1, key), (2, other_cut), (4, key)]);
        let replacement = SourceBrowser::new(key.profile, [key, other_cut, key, key]).unwrap();
        assert!(candidates(&rows, source, &replacement).is_none());
        let mut history = client
            .submit(move |db| {
                let mut history = MarkHistory::default();
                let initial = db.photo_marks(key).unwrap();
                let rated = history.set(db, initial, Mark::Rating(5)).unwrap();
                let red = history
                    .set(db, rated, Mark::Color(Some(ColorLabel::Red)))
                    .unwrap();
                history.set(db, red, Mark::Rejected(true)).unwrap();
                history
            })
            .unwrap()
            .recv()
            .await
            .unwrap();
        let red = Field::Color.next(Field::Rating.next(Criteria::default()));
        let kept = Field::Rejection.next(red);
        let rejected = Field::Rejection.next(kept);
        let unrated = Criteria {
            rating: PhotoRatingFilter::Unrated,
            color: PhotoColorFilter::Unlabelled,
            rejected: None,
        };
        let select = |filter| matching(client.clone(), photos.clone(), filter, CancelToken::new());
        assert_eq!(select(unrated).await.unwrap(), HashSet::from([2]));
        assert_eq!(select(rejected).await.unwrap(), HashSet::from([1, 4]));
        rows.filter_marked(&select(kept).await.unwrap(), 0.);
        assert!(rows.selected().is_none());
        assert!(rows.source_has_photos);
        history = client
            .submit(move |db| {
                history.undo(db).unwrap();
                history
            })
            .unwrap()
            .recv()
            .await
            .unwrap();
        rows.filter_marked(&select(kept).await.unwrap(), 0.);
        assert_eq!(rows.selected().unwrap().slot, 4);
        assert_eq!(rows.target(), Some(1));
        assert!(select(rejected).await.unwrap().is_empty());
        client
            .submit(move |db| {
                history.redo(db).unwrap();
            })
            .unwrap()
            .recv()
            .await
            .unwrap();
        assert!(select(kept).await.unwrap().is_empty());
        let stop = CancelToken::new();
        let state = State {
            criteria: red,
            pending: Some(stop.clone()),
            failed: false,
        };
        assert!(state.owns(&stop));
        assert!(!state.owns(&CancelToken::new()));
        drop(state);
        assert!(matches!(
            matching(client.clone(), photos.clone(), red, stop).await,
            Err(DbError::Stale)
        ));
        worker.shutdown().unwrap();
        let reopened = ProfileWorker::start(root, ProfileMode::Normal)
            .await
            .unwrap();
        let current = reopened.client();
        assert!(!source.current(&browser, current.profile_id(), current.session_id()));
        assert_eq!(
            matching(current, photos, rejected, CancelToken::new())
                .await
                .unwrap(),
            HashSet::from([1, 4])
        );
        reopened.shutdown().unwrap();
    });
}
