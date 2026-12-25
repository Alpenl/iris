use std::time::Instant;

use iris_core::player::{PlayerActionError, SessionEvent};

use super::support::{FakePlayer, TempDir, wait_until};
use super::{ResolveEntryParams, nas_fixture, pending_variant, playback_model};
use crate::model::AppModel;
use crate::playback::{MediaKeyInput, MediaKeyOutcome, PlaybackClaimState};

fn start_open(app: &mut AppModel<FakePlayer>, entry_id: &str) {
    let now = Instant::now();
    let out = app.open_plugin_item(
        ResolveEntryParams {
            plugin_id: "demo.nas",
            source_id: "nas",
            entry_id,
            variant: None,
            title: None,
        },
        None,
        None,
        now,
    );
    for effect in &out.effects {
        app.apply_plugin_media_side_effect(effect, now);
    }
}

fn await_open(app: &mut AppModel<FakePlayer>) {
    wait_until("candidate admitted", || {
        let now = Instant::now();
        let (out, _) = app.poll_plugins(now);
        for effect in &out.effects {
            app.apply_plugin_media_side_effect(effect, now);
        }
        app.plugins.stream.opening.is_some() || app.plugins.can_retry_stream()
    });
}

fn complete_open(app: &mut AppModel<FakePlayer>) {
    await_open(app);
    app.playback.session_mut().simulate_loaded();
    app.process_session_updates(vec![SessionEvent::Loaded], false, Instant::now());
    assert!(app.switchable_stream().is_some());
}

#[test]
fn variant_handoff_inherits_pause_resume_and_sibling_yield_in_either_ack_order() {
    let (_server, mut rig) = nas_fixture();
    let dir = TempDir::new("variant-handoff");
    let now = Instant::now();
    let mut app = playback_model(&dir, now);
    std::mem::swap(&mut app.plugins, &mut rig.ctrl);
    start_open(&mut app, "ep1");
    complete_open(&mut app);
    for ack_first in [false, true] {
        for (pause, sibling) in [(true, false), (false, false), (true, true), (false, false)] {
            assert_ne!(app.playback.session().state.paused, pause);
            let now = Instant::now();
            let out = app.switch_stream_variant("720p", now).unwrap();
            for effect in &out.effects {
                app.apply_plugin_media_side_effect(effect, now);
            }
            assert!(app.plugins.has_pending_resolve());
            assert!(!app.has_media_load_pending());
            if sibling {
                assert!(app.yield_playback_to_sibling());
            } else {
                let command = app.playback.toggle_pause();
                assert!(command.error.is_none());
                assert_eq!(command.claimed_playback, !pause);
            }
            // Old-generation events are discarded when the new stream opens.
            // The handoff must work even if the old ack never reaches the model.
            if ack_first {
                app.process_session_updates(vec![SessionEvent::Paused(pause)], false, now);
            }
            complete_open(&mut app);
            assert_eq!(app.playback.session().state.paused, pause);
            assert_eq!(app.should_claim_playback_after_open(), !pause);
            assert_eq!(app.holds_active_playback_claim(), !pause);
        }
    }
    app.shutdown_plugins();
}

#[test]
fn accepted_native_navigation_retires_the_candidate_before_any_backend_event() {
    let dir = TempDir::new("variant-seek");
    let now = Instant::now();
    let mut app = playback_model(&dir, now);
    let mut dispatch = |run: fn(&mut AppModel<FakePlayer>)| {
        app.plugins.browse.pending_resolve = Some(pending_variant(now));
        run(&mut app);
        assert!(!app.plugins.has_pending_resolve());
    };
    dispatch(|app| app.seek_percent(70., true).unwrap());
    dispatch(|app| app.seek_percent(70., false).unwrap());
    dispatch(|app| assert!(app.seek_absolute(2.1).error.is_none()));
    dispatch(|app| assert!(app.seek_relative_step(true).error.is_none()));
    dispatch(|app| {
        assert!(matches!(
            app.handle_media_key(MediaKeyInput::Seek(2.1)),
            MediaKeyOutcome::Executed {
                claimed_playback: false
            }
        ))
    });
    dispatch(|app| assert!(app.frame_step(false).error.is_none()));
    dispatch(|app| assert!(app.replay_current().error.is_none()));
    app.shutdown_plugins();
}

#[test]
fn rejected_commands_and_no_op_seeks_leave_the_live_handoff_intact() {
    let dir = TempDir::new("variant-reject");
    let now = Instant::now();
    let mut app = playback_model(&dir, now);
    app.plugins.browse.pending_resolve = Some(pending_variant(now));
    app.playback.session_mut().fail_execute = Some(PlayerActionError::NotSeekable);
    assert!(app.seek_absolute(2.1).error.is_some());
    assert!(app.seek_percent(70., true).is_err());
    assert!(matches!(
        app.handle_media_key(MediaKeyInput::Seek(2.1)),
        MediaKeyOutcome::Failed(_)
    ));
    assert!(app.playback.toggle_pause().error.is_some());
    assert_eq!(
        app.playback.playback_claim_state(),
        PlaybackClaimState::Active
    );
    app.playback.session_mut().fail_execute = None;
    assert!(app.step_chapter(true).osd.is_some());
    assert!(app.seek_subtitle_cue(true).osd.is_some());
    assert!(matches!(
        app.handle_media_key(MediaKeyInput::Next),
        MediaKeyOutcome::StepQueue { .. }
    ));
    assert!(app.plugins.has_pending_resolve());
    app.shutdown_plugins();
}

#[test]
fn removing_the_resolved_child_source_retires_opening_playing_and_retrying_streams() {
    use iris_api::SourceManageAction;

    #[derive(Clone, Copy, Debug)]
    enum Stage {
        Opening,
        Playing,
        Retry,
        Retrying,
    }

    let mut survivors = Vec::new();
    for stage in [
        Stage::Opening,
        Stage::Playing,
        Stage::Retry,
        Stage::Retrying,
    ] {
        let (_server, mut rig) = nas_fixture();
        let dir = TempDir::new("remove-child");
        let mut app = playback_model(&dir, Instant::now());
        std::mem::swap(&mut app.plugins, &mut rig.ctrl);
        app.playback.session_mut().fail_open_scoped =
            matches!(stage, Stage::Retry | Stage::Retrying);
        start_open(&mut app, "mix");
        if matches!(stage, Stage::Playing) {
            complete_open(&mut app);
            assert_eq!(
                app.plugins.active_stream_meta().unwrap().resolved_child,
                Some(("courses".into(), "ep1".into()))
            );
        } else {
            await_open(&mut app);
            if matches!(stage, Stage::Retrying) {
                app.playback.session_mut().fail_open_scoped = false;
                assert!(app.retry_stream(Instant::now()).is_some());
                assert!(app.plugins.has_pending_resolve());
            }
        }
        let active = |app: &AppModel<FakePlayer>| {
            app.plugins.stream.opening.is_some()
                || app.plugins.active_stream_meta().is_some()
                || app.plugins.can_retry_stream()
                || app.plugins.has_pending_resolve()
                || app.playback.session().scoped.is_some()
        };
        app.manage_plugin_source(
            "other",
            "courses",
            SourceManageAction::Remove,
            Instant::now(),
        );
        assert!(active(&app), "{stage:?}");
        app.manage_plugin_source(
            "demo.nas",
            "courses",
            SourceManageAction::Remove,
            Instant::now(),
        );
        if active(&app) {
            survivors.push(stage);
        }
        app.shutdown_plugins();
    }
    assert!(survivors.is_empty(), "{survivors:?}");
}
