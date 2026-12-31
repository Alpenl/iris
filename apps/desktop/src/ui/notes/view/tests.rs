use super::{
    attempt,
    follow::destination,
    keep::{Waiting, pieces},
    progress::{Job, Progress},
    tabs::{Leave, carry, leave, neighbor, step},
};
use crate::{
    profile::ProfileWorker,
    ui::notes::{Destination, store},
};
use futures::executor::block_on;
use iris_data::{ProfileMode, db::DbError};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[test]
fn closing_never_drops_text() {
    let fresh = Progress::opened(1, false, false);
    assert_eq!(leave(&fresh, true), Leave::Remove);

    // Typed and deleted again before anything was stored.
    let mut blank = Progress::opened(1, false, false);
    blank.edited(2);
    assert_eq!(leave(&blank, true), Leave::Remove);
    assert_eq!(leave(&blank, false), Leave::Save);

    // Emptying a saved note is an edit like any other.
    let mut emptied = Progress::opened(1, true, true);
    assert_eq!(leave(&emptied, false), Leave::Remove);
    emptied.edited(2);
    assert_eq!(leave(&emptied, true), Leave::Save);

    emptied.want(Job::Save);
    emptied.next();
    emptied.done(false);
    assert_eq!(leave(&emptied, true), Leave::Stay);
}

#[test]
fn tabs_wrap_around_and_closing_moves_to_a_neighbour() {
    assert_eq!(step(2, 3, false), 0);
    assert_eq!(step(0, 3, true), 2);
    assert_eq!(step(0, 1, true), 0);
    assert_eq!(neighbor(1, 2), Some(1));
    assert_eq!(neighbor(2, 2), Some(1));
    assert_eq!(neighbor(0, 0), None);
}

#[test]
fn a_dragged_tab_takes_the_place_it_is_dropped_on() {
    let moved = |from, to| {
        let mut tabs = vec!['a', 'b', 'c'];
        carry(&mut tabs, from, to);
        String::from_iter(tabs)
    };
    assert_eq!(moved(0, 1), "bac");
    assert_eq!(moved(0, 2), "bca");
    assert_eq!(moved(2, 0), "cab");
    assert_eq!(moved(1, 1), "abc");
}

#[test]
fn links_lead_to_known_places_only() {
    let a = "a".repeat(64);
    assert!(matches!(
        destination(&format!("#t=5000&media={a}")),
        Some(Destination::Time(_))
    ));
    assert!(matches!(
        destination(&format!("#p=1,2&media={a}")),
        Some(Destination::Point(_))
    ));
    assert!(matches!(
        destination("https://example.com"),
        Some(Destination::Web(_))
    ));
    assert_eq!(
        destination("镜头笔记"),
        Some(Destination::Note("镜头笔记".into()))
    );
    for target in [
        "file:///etc/hosts",
        "mailto:a@example.com",
        "x://y",
        "#t=x",
        " ",
    ] {
        assert_eq!(destination(target), None, "{target}");
    }
}

#[test]
fn a_flush_waits_for_kept_text_and_reports_what_is_only_in_memory() {
    let mut waiting = Waiting::default();
    assert_eq!(waiting.verdict(), Some(true));
    let (first, second) = (waiting.push("一".into()), waiting.push("二".into()));
    assert_eq!(waiting.verdict(), None);

    waiting.stored(first);
    assert!(waiting.failed(second));
    assert!(!waiting.failed(second), "said once, not on every try");
    assert_eq!(waiting.verdict(), Some(false));
    assert_eq!(waiting.text(second), Some("二"));

    // The next flush judges by a newer try, not by the old failure.
    waiting.ask_again();
    assert_eq!(waiting.verdict(), None);
    waiting.stored(second);
    assert_eq!(waiting.verdict(), Some(true));
}

#[test]
fn long_text_is_kept_whole_across_notes() {
    let text = "字a".repeat(50);
    let parts = pieces(&text, 10);
    assert!(parts.iter().all(|part| part.len() <= 10));
    assert_eq!(parts.concat(), text);
    assert_eq!(pieces(" 短\n", 10), [" 短\n"]);
    assert!(pieces("", 10).is_empty());
}

/// The profile refuses the job twice; the text goes along each time.
#[test]
fn a_busy_profile_is_asked_again_with_the_same_text() {
    let dir = tempfile::TempDir::new().unwrap();
    let worker = block_on(ProfileWorker::start(
        dir.path().to_owned(),
        ProfileMode::Normal,
    ))
    .unwrap();
    let client = worker.client();
    let tries = Arc::new(AtomicUsize::new(0));
    let pauses = AtomicUsize::new(0);
    let text = "没提交的草稿".to_owned();
    let run = |refusals: usize| {
        tries.store(0, Ordering::SeqCst);
        pauses.store(0, Ordering::SeqCst);
        let (tries, text) = (tries.clone(), text.clone());
        let job = move |_: &mut iris_data::db::Database<'_>| -> store::Result<String> {
            if tries.fetch_add(1, Ordering::SeqCst) < refusals {
                Err(DbError::Busy)
            } else {
                Ok(text.clone())
            }
        };
        block_on(attempt(&client, job, || {
            pauses.fetch_add(1, Ordering::SeqCst);
            std::future::ready(())
        }))
    };
    assert_eq!(run(2).unwrap(), text);
    assert_eq!(pauses.load(Ordering::SeqCst), 2);
    assert!(matches!(run(usize::MAX), Err(DbError::Busy)));
}
