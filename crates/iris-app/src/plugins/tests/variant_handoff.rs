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
                let id = app.playback.session().state.pause_receipt.unwrap();
                app.process_session_updates(
                    vec![
                        SessionEvent::CommandReply { id, error: 0 },
                        SessionEvent::Paused(pause),
                    ],
                    false,
                    now,
                );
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
fn only_the_last_pause_receipt_can_release_a_handoff_claim() {
    let (_server, mut rig) = nas_fixture();
    let dir = TempDir::new("variant-pause-receipts");
    let now = Instant::now();
    let mut app = playback_model(&dir, now);
    std::mem::swap(&mut app.plugins, &mut rig.ctrl);
    start_open(&mut app, "ep1");
    complete_open(&mut app);

    // Reverse the sequence from the newly paused media as well.
    for paused in [true, false] {
        let out = app.switch_stream_variant("720p", now).unwrap();
        for effect in &out.effects {
            app.apply_plugin_media_side_effect(effect, now);
        }
        let [first, second, last] = [paused, !paused, paused].map(|target| {
            let action = app.playback.toggle_pause();
            assert!(action.error.is_none());
            assert_eq!(action.claimed_playback, !target);
            app.playback.session().state.pause_receipt.unwrap()
        });
        for (id, stale) in [(first, paused), (second, !paused)] {
            app.process_session_updates(
                vec![SessionEvent::CommandReply { id, error: 0 }],
                false,
                now,
            );
            let report = app.process_session_updates(vec![SessionEvent::Paused(stale)], false, now);
            if paused {
                assert!(!report.became_actively_playing);
            }
            assert_eq!(app.holds_active_playback_claim(), !paused);
            assert_eq!(app.playback.session().state.pause_receipt, Some(last));
        }
        complete_open(&mut app);
        assert_eq!(app.playback.session().state.paused, paused);
        assert_eq!(app.playback.session().state.pause_receipt, None);
        app.process_session_updates(
            vec![SessionEvent::CommandReply {
                id: last,
                error: -1,
            }],
            false,
            now,
        );
        assert_eq!(app.holds_active_playback_claim(), !paused);
    }
    app.shutdown_plugins();
}

#[test]
fn pause_ack_handles_coalesced_properties_rejection_failure_and_overflow() {
    let dir = TempDir::new("variant-pause-ack");
    let now = Instant::now();
    let mut app = playback_model(&dir, now);
    let toggle = |app: &mut AppModel<FakePlayer>| {
        assert!(app.playback.toggle_pause().error.is_none());
        app.playback.session().state.pause_receipt.unwrap()
    };
    let first = toggle(&mut app);
    let resume = toggle(&mut app);
    // mpv can coalesce both property changes to the already observed false.
    app.process_session_updates(
        vec![
            SessionEvent::CommandReply {
                id: first,
                error: -1,
            },
            SessionEvent::CommandReply {
                id: resume,
                error: 0,
            },
        ],
        false,
        now,
    );
    assert_eq!(
        app.playback.playback_claim_state(),
        PlaybackClaimState::Active
    );

    let pause = toggle(&mut app);
    app.playback.session_mut().fail_execute = Some(PlayerActionError::NotSeekable);
    assert!(app.playback.toggle_pause().error.is_some());
    assert_eq!(app.playback.session().state.pause_receipt, Some(pause));
    assert!(!app.holds_active_playback_claim());
    app.process_session_updates(
        vec![SessionEvent::CommandReply {
            id: pause,
            error: -1,
        }],
        false,
        now,
    );
    assert!(app.holds_active_playback_claim());
    app.playback.session_mut().fail_execute = None;
    toggle(&mut app);
    app.process_session_updates(vec![SessionEvent::QueueOverflow], false, now);
    assert_eq!(
        app.playback.playback_claim_state(),
        PlaybackClaimState::Active
    );
    assert_eq!(app.playback.session().state.pause_receipt, None);
    app.shutdown_plugins();
}

#[test]
fn variant_switch_waits_for_a_position_after_the_accepted_seek() {
    use super::support::RecordedOp;

    let (_server, mut rig) = nas_fixture();
    let dir = TempDir::new("variant-after-seek");
    let now = Instant::now();
    let mut app = playback_model(&dir, now);
    std::mem::swap(&mut app.plugins, &mut rig.ctrl);
    start_open(&mut app, "ep1");
    complete_open(&mut app);
    for paused in [false, true] {
        app.playback.session_mut().state.paused = paused;
        app.playback.session_mut().state.time_pos = 12.5;
        assert!(app.seek_absolute(80.).repositioned);
        assert!(app.switchable_stream().is_none());
        assert!(app.switch_stream_variant("720p", now).is_none());
        let early = app.process_session_updates(
            vec![SessionEvent::Position(12.6), SessionEvent::Seek],
            false,
            now,
        );
        assert!(early.changes.seeked && !early.changes.seek_settled);
        let advance = app.advance_plugin_seek(now);
        for effect in &advance.effects {
            app.apply_plugin_media_side_effect(effect, now);
        }
        assert!(app.switch_stream_variant("720p", now).is_none());
        let landed = app.process_session_updates(vec![SessionEvent::Position(80.)], false, now);
        assert!(landed.changes.seek_settled);
        let out = app.switch_stream_variant("720p", now).unwrap();
        for effect in &out.effects {
            app.apply_plugin_media_side_effect(effect, now);
        }
        complete_open(&mut app);
        let resume = app
            .playback
            .session()
            .ops
            .iter()
            .rev()
            .find_map(|op| match op {
                RecordedOp::OpenScoped { resume, .. } => Some(*resume),
                _ => None,
            });
        assert_eq!(resume, Some(80.));
        assert_eq!(app.playback.session().state.paused, paused);
    }
    app.shutdown_plugins();
}

#[test]
fn only_a_valid_plugin_chapter_seek_retires_the_candidate() {
    let (_server, mut rig) = nas_fixture();
    let dir = TempDir::new("variant-chapter");
    let now = Instant::now();
    let mut app = playback_model(&dir, now);
    std::mem::swap(&mut app.plugins, &mut rig.ctrl);
    start_open(&mut app, "ep1");
    complete_open(&mut app);
    let state = &mut app.playback.session_mut().state;
    assert!(!state.chapters.is_empty());
    state.current_chapter = state.chapters.len() as i64 - 1;

    let out = app.switch_stream_variant("720p", now).unwrap();
    for effect in &out.effects {
        app.apply_plugin_media_side_effect(effect, now);
    }
    let before = app.playback.session().ops.len();
    let step = app.step_chapter(true);
    assert!(step.error.is_none() && !step.repositioned);
    assert!(app.plugins.has_pending_resolve());
    assert_eq!(app.playback.session().ops.len(), before);
    complete_open(&mut app);

    let out = app.switch_stream_variant("720p", now).unwrap();
    for effect in &out.effects {
        app.apply_plugin_media_side_effect(effect, now);
    }
    app.playback.session_mut().state.current_chapter = -1;
    assert!(app.step_chapter(true).repositioned);
    assert!(!app.plugins.has_pending_resolve());
    assert!(app.switchable_stream().is_none());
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
    use iris_api::{SourceManageAction, v2::HostEvent};

    #[derive(Clone, Copy, Debug)]
    enum Stage {
        Resolving,
        Opening,
        Playing,
        Retry,
        Retrying,
    }

    for (stage, external) in [
        (Stage::Resolving, false),
        (Stage::Opening, false),
        (Stage::Playing, false),
        (Stage::Retry, false),
        (Stage::Retrying, false),
        (Stage::Opening, true),
        (Stage::Playing, true),
        (Stage::Retry, true),
        (Stage::Retrying, true),
    ] {
        let (_server, mut rig) = nas_fixture();
        let dir = TempDir::new("remove-child");
        let mut app = playback_model(&dir, Instant::now());
        std::mem::swap(&mut app.plugins, &mut rig.ctrl);
        app.playback.session_mut().fail_open_scoped =
            matches!(stage, Stage::Retry | Stage::Retrying);
        start_open(&mut app, "mix");
        if matches!(stage, Stage::Resolving) {
            // The parent ticket does not mention courses until the first resolve reply.
            assert!(app.plugins.has_pending_resolve());
        } else if matches!(stage, Stage::Playing) {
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
                || app.plugins.retry_stream_request().is_some()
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
        if external {
            // Simulate an update from another window, without local pre-removal cleanup.
            app.plugins.window.send_to(
                "demo.nas",
                HostEvent::SourceManage {
                    source_id: "courses".into(),
                    action: SourceManageAction::Remove,
                },
            );
        } else {
            let now = Instant::now();
            let out =
                app.manage_plugin_source("demo.nas", "courses", SourceManageAction::Remove, now);
            for effect in &out.effects {
                app.apply_plugin_media_side_effect(effect, now);
            }
            if !matches!(stage, Stage::Resolving) {
                assert!(
                    !active(&app),
                    "known child must retire immediately: {stage:?}"
                );
            }
        }
        let poll = |app: &mut AppModel<FakePlayer>| {
            let now = Instant::now();
            let (out, _) = app.poll_plugins(now);
            for effect in &out.effects {
                app.apply_plugin_media_side_effect(effect, now);
            }
        };
        wait_until("source removal and resolve processed", || {
            poll(&mut app);
            !app.plugins.has_pending_resolve()
                && app
                    .plugins
                    .media_sources()
                    .iter()
                    .map(|(_, _, s)| s.id.as_str())
                    .eq(["nas"])
        });
        assert!(!active(&app), "{stage:?}, external={external}");

        if matches!(stage, Stage::Resolving) {
            // Once the catalog changed, even a fresh reply cannot reopen courses.
            start_open(&mut app, "mix");
            wait_until("late child resolve consumed", || {
                poll(&mut app);
                !app.plugins.has_pending_resolve()
            });
            assert!(!active(&app));
            start_open(&mut app, "ep1");
            complete_open(&mut app);
        }
        app.shutdown_plugins();
    }
}
