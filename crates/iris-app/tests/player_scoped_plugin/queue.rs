//! Deliver real mpv events after editing the queue or starting another preparation.
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use futures::channel::mpsc::UnboundedReceiver;
use iris_app::{
    AppModel, CatalogController, LocalOpenIntent, MediaOpenCommit, PlaybackOrchestrator,
    PluginController, StepAction, workbench::WorkbenchController,
};
use iris_core::{
    catalog::{QueueItem, SidebarMode},
    library::{Kind, SortBy, SortOrder, safe_resolve_path},
    media_uri::MediaUri,
    player::{Session, SessionUpdate, prepare},
    store::Store,
    vault::CredentialVault,
};

use super::support::{TempDir, silent_wav, wait_until};

fn window(dir: &Path) -> (AppModel, UnboundedReceiver<SessionUpdate>) {
    let host = iris_plugin_host::PluginHost::open_in(dir, CredentialVault::in_memory(), &[], false)
        .unwrap();
    let (plugins, _wake) = PluginController::open_window(host, &[], "graphite", Instant::now());
    let catalog = CatalogController::with_stores(
        Default::default(),
        Store::load_from_dir(dir),
        SidebarMode::Browse,
        SortBy::Name,
        SortOrder::Asc,
    );
    let (player, rx) =
        PlaybackOrchestrator::open_window(Session::new_headless(true).unwrap(), Instant::now())
            .unwrap();
    let mut app = AppModel::from_parts(
        player,
        catalog,
        plugins,
        WorkbenchController::new(Default::default(), Default::default()),
    );
    app.apply_startup_session_settings();
    (app, rx)
}

fn audio(dir: &Path, name: &str) -> PathBuf {
    let path = safe_resolve_path(dir).join(name);
    std::fs::write(&path, silent_wav()).unwrap();
    path
}

fn commit(app: &mut AppModel, generation: u64, path: &Path) -> MediaOpenCommit {
    app.commit_prepared_local_open(
        generation,
        prepare(path, None),
        LocalOpenIntent::Select,
        Instant::now(),
    )
}

fn loaded(app: &mut AppModel, rx: &mut UnboundedReceiver<SessionUpdate>) {
    wait_until(Duration::from_secs(6), "native queue load", || {
        while let Ok(event) = rx.try_recv() {
            app.process_session_updates(vec![event], false, Instant::now());
        }
        app.playback_view().is_loaded()
    });
}

#[test]
fn leaving_privacy_after_queue_admission_keeps_the_item_private() {
    let dir = TempDir::new("queue-privacy");
    let (mut app, mut rx) = window(&dir);
    let a = audio(&dir, "A.wav");
    let uri = MediaUri::from(a.clone());
    app.set_privacy_mode(true);
    assert!(app.push_queue_item(QueueItem::new(uri.clone(), "A", Kind::Audio)));
    app.select_manual_queue();
    let generation = app.begin_local_open(Some(a.clone()));
    assert!(matches!(
        commit(&mut app, generation, &a),
        MediaOpenCommit::Opened { .. }
    ));
    assert!(!app.playback_view().is_loaded());
    app.set_privacy_mode(false);
    app.clear_local_preview_load();
    assert!(app.catalog().queue().is_empty());
    assert!(app.catalog().store().playback_progress_suppressed());
    loaded(&mut app, &mut rx);
    app.save_current_progress_sync();
    assert!(app.catalog().store().playback_progress_suppressed());
    assert!(!app.catalog().store().recent().contains(&uri));
    assert!(!Store::load_from_dir(&dir).recent().contains(&uri));
    app.shutdown_plugins();
}

#[test]
fn local_preparation_cannot_claim_a_reinserted_alias() {
    let dir = TempDir::new("queue-alias");
    let (mut app, mut rx) = window(&dir);
    let a = audio(&dir, "A.wav");
    let item = |title| QueueItem::new(MediaUri::from(a.clone()), title, Kind::Audio);
    assert!(app.push_queue_item(item("A2")));
    app.select_manual_queue();
    let generation = app.begin_local_open(Some(a.clone()));
    assert_eq!(app.remove_queue_at(0).unwrap().title, "A2");
    assert!(app.push_queue_item(item("A1")));
    assert!(matches!(
        commit(&mut app, generation, &a),
        MediaOpenCommit::Opened { .. }
    ));
    loaded(&mut app, &mut rx);
    assert_eq!(app.playlist_view().current_queue_index(), None);
    assert!(app.can_step_media(1));
    assert!(
        matches!(app.step_media(1, true, Instant::now()), StepAction::OpenMediaUri { title: Some(title), .. } if title == "A1")
    );
    app.shutdown_plugins();
}

#[test]
fn a_second_preparation_only_supersedes_the_cut_in_when_it_replaces_the_session() {
    #[derive(Clone, Copy, Debug)]
    enum Case {
        Pending,
        Cancel,
        Failed,
        Replaced,
    }
    use Case::*;
    for case in [Pending, Cancel, Failed, Replaced] {
        let dir = TempDir::new("queue-cut-in");
        let (mut app, mut rx) = window(&dir);
        let source = audio(&dir, "source.wav");
        let a = audio(&dir, "A.wav");
        let b = audio(&dir, "B.wav");
        let uri = MediaUri::from(a.clone());
        let generation = app.begin_local_open(Some(source.clone()));
        assert!(matches!(
            commit(&mut app, generation, &source),
            MediaOpenCommit::Opened { .. }
        ));
        loaded(&mut app, &mut rx);
        assert!(app.push_queue_item(QueueItem::new(uri.clone(), "A", Kind::Audio)));
        assert!(app.push_queue_item(QueueItem::new(MediaUri::from(b.clone()), "B", Kind::Audio)));
        assert!(
            matches!(app.step_media(1, true, Instant::now()), StepAction::OpenMediaUri { uri: next, .. } if next == uri)
        );
        let generation = app.begin_local_open(Some(a.clone()));
        assert!(matches!(
            commit(&mut app, generation, &a),
            MediaOpenCommit::Opened { .. }
        ));
        assert!(!app.playback_view().is_loaded());
        assert!(!app.catalog().store().recent().contains(&uri));
        let other = if matches!(case, Replaced) {
            b.clone()
        } else {
            dir.join("missing.wav")
        };
        let generation = app.begin_local_open(Some(other.clone()));
        match case {
            Pending => {}
            Cancel => assert!(app.cancel_in_flight_media_loads()),
            Failed => assert!(matches!(
                commit(&mut app, generation, &other),
                MediaOpenCommit::Failed { .. }
            )),
            Replaced => assert!(matches!(
                commit(&mut app, generation, &other),
                MediaOpenCommit::Opened { .. }
            )),
        }
        loaded(&mut app, &mut rx);
        if matches!(case, Pending) {
            assert!(app.cancel_in_flight_media_loads());
        }
        app.save_current_progress_sync();
        let expected = !matches!(case, Replaced);
        assert_eq!(
            app.catalog().store().recent().contains(&uri),
            expected,
            "{case:?}"
        );
        assert_eq!(
            Store::load_from_dir(&dir).recent().contains(&uri),
            expected,
            "{case:?}"
        );
        if expected {
            assert_eq!(
                app.playlist_view().current_queue_index(),
                Some(0),
                "{case:?}"
            );
            assert!(
                matches!(app.step_media(1, true, Instant::now()), StepAction::OpenMediaUri { uri: MediaUri::Local(next), .. } if next == b)
            );
            assert_eq!(app.playlist_view().played_queue_item(0).unwrap().uri, uri);
        } else {
            assert_eq!(
                app.playback_view().current_media_uri(),
                Some(MediaUri::from(b))
            );
        }
        app.shutdown_plugins();
    }
}
