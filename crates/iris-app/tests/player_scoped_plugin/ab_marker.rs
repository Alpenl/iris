//! Store round-trip in the default suite. scripts/test-ab-playback.py also supplies
//! a sparse-GOP fixture and starts this test in independent writer/reader processes.
use std::path::Path;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use iris_core::media_uri::MediaUri;
use iris_core::player::{Command, Session, SessionEvent, prepare};
use iris_core::settings::Hwdec;
use iris_core::store::{AnnotationEdit, Store, TimeMarker};
use serde_json::json;

use super::support::{TempDir, drain, silent_wav, wait_until};

const START: f64 = 1.375;
const END: f64 = 3.125;
const POLL_MS: u64 = 5;

fn observe_loops(path: &Path) -> Vec<(u128, f64)> {
    let mut session = Session::new_headless(true).unwrap();
    session.set_hwdec(Hwdec::Off);
    let mut events = session.events().unwrap();
    session.open(prepare(path, None).unwrap(), 0.).unwrap();
    wait_until(Duration::from_secs(5), "load sparse GOP", || {
        drain(&mut session, &mut events);
        session.state().loaded && session.state().duration >= END && session.state().paused
    });
    assert_eq!(session.current(), Some(path));
    session
        .execute(Command::SetAbLoop {
            start: START,
            end: END,
        })
        .unwrap();
    wait_until(Duration::from_secs(3), "apply A-B properties", || {
        drain(&mut session, &mut events);
        session.state().ab_start == Some(START) && session.state().ab_end == Some(END)
    });
    let started = Instant::now();
    session.execute(Command::SetPaused(false)).unwrap();
    let (mut previous, mut wraps) = (0., 0);
    let mut samples = Vec::new();
    'play: loop {
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "A-B stalled after {wraps} loops"
        );
        while let Ok(update) = events.try_recv() {
            match session.apply_update(&update) {
                Some(SessionEvent::Position(position)) => {
                    assert!(position.is_finite() && samples.len() < 2048);
                    samples.push((started.elapsed().as_micros(), *position));
                    if previous - *position > (END - START) / 2. {
                        wraps += 1;
                        if wraps == 3 {
                            break 'play;
                        }
                    }
                    previous = *position;
                }
                Some(SessionEvent::QueueOverflow | SessionEvent::Error(_)) => {
                    panic!("mpv playback error")
                }
                _ => {}
            }
        }
        thread::sleep(Duration::from_millis(POLL_MS));
    }
    session.execute(Command::ClearAbLoop).unwrap();
    session.stop().unwrap();
    session.shutdown();
    samples
}

#[test]
fn personal_marker_survives_store_reopen() {
    let phase = std::env::var("IRIS_AB_PROBE_PHASE").unwrap_or_default();
    let temp;
    let path = match phase.as_str() {
        "" => {
            temp = TempDir::new("ab-marker");
            let path = temp.join("reference.wav");
            std::fs::write(&path, silent_wav()).unwrap();
            path
        }
        "writer" | "reader" => std::env::current_dir().unwrap().join("reference.mp4"),
        _ => panic!("unknown A-B probe phase"),
    };
    let media = prepare(&path, None).unwrap().target().unwrap().to_owned();
    let uri = MediaUri::Local(media.clone());
    let directory = media.parent().unwrap().join("store");
    let marker = TimeMarker {
        id: "ab-start".into(),
        position_ms: 1375,
        label: "Loop A".into(),
        color: None,
    };
    let mut samples = Vec::new();
    if phase != "reader" {
        std::fs::create_dir(&directory).unwrap();
        if phase == "writer" {
            samples = observe_loops(&media);
        }
        let store = Store::load_from_dir(&directory);
        assert!(store.annotations(&uri).is_none());
        let edit = AnnotationEdit::UpsertMarker {
            marker: marker.clone(),
        };
        store
            .annotation_target()
            .unwrap()
            .transact(
                Some((std::slice::from_ref(&uri), &edit)),
                "ab-test",
                |_, _| Ok(Arc::new(())),
                || Ok(()),
            )
            .unwrap();
    }
    let reopened = Store::load_from_dir(&directory);
    let saved = &reopened.annotations(&uri).unwrap().markers;
    assert_eq!(saved.len(), 1);
    let actual = saved.get(&marker.id).unwrap();
    assert_eq!(actual, &marker);
    if phase.is_empty() {
        assert_eq!(std::fs::read(media).unwrap(), silent_wav());
    } else {
        println!(
            "IRIS_AB_PROBE={}",
            json!({
                "phase": phase, "pid": std::process::id(), "marker": actual, "start": START, "end": END,
                "poll_ms": POLL_MS, "samples": samples,
            })
        );
    }
}
