//! Independent, deliberately simple forward model for the reverse bitmap implementation.

use std::mem::discriminant;

use crate::player::{AudioDevice, SessionEvent, SessionUpdate, coalesce_updates};
use SessionEvent::*;

fn update(playlist_entry_id: Option<i64>, event: SessionEvent) -> SessionUpdate {
    SessionUpdate {
        playlist_entry_id,
        event,
    }
}

fn reference(batch: &[SessionUpdate]) -> Vec<SessionUpdate> {
    let mut output = Vec::new();
    let mut pending = Vec::<SessionUpdate>::new();
    for next in batch {
        match next.event {
            Seek
            | CommandReply { .. }
            | StepObserved { .. }
            | Paused(_)
            | Buffering(_)
            | Hardware(_)
            | SubtitleTrack(_)
            | SecondarySubtitleTrack(_)
            | Ended(_)
            | Audio(_)
            | Loaded
            | PlaybackRestart
            | Reconfigured
            | QueueOverflow
            | Error(_) => {
                output.append(&mut pending);
                output.push(next.clone());
            }
            _ => {
                // Replace the previous value at the *new* position. Unrelated
                // properties and events for other entries keep their order.
                pending.retain(|old| {
                    old.playlist_entry_id != next.playlist_entry_id
                        || discriminant(&old.event) != discriminant(&next.event)
                });
                pending.push(next.clone());
            }
        }
    }
    output.append(&mut pending);
    output
}

#[track_caller]
fn check(batch: Vec<SessionUpdate>) {
    let len = batch.len();
    let expected = reference(&batch);
    let first = coalesce_updates(batch);
    let second = coalesce_updates(first.clone());
    // Report only the first differing event, even for the 1,025-event heap case.
    for (pass, result) in [(1, first), (2, second)] {
        for index in 0..expected.len().max(result.len()) {
            assert_eq!(
                result.get(index),
                expected.get(index),
                "len={len}, pass={pass}, event={index}"
            );
        }
    }
}

#[test]
fn paused_splits_updates_for_the_same_entry() {
    let input = vec![
        update(Some(7), Position(1.)),
        update(None, Paused(true)),
        update(Some(7), Position(2.)),
    ];
    assert_eq!(coalesce_updates(input.clone()), input);
}

#[test]
fn different_entries_and_unscoped_properties_never_replace_each_other() {
    let input = vec![
        update(Some(1), Volume(1.)),
        update(None, Volume(2.)),
        update(Some(2), Volume(3.)),
        update(Some(1), Volume(4.)),
    ];
    assert_eq!(coalesce_updates(input.clone()), input[1..]);
}

#[test]
fn sixty_fifth_event_survives_without_reusing_the_first_bit() {
    let prefix: Vec<_> = (1..=64)
        .map(|i| update(Some(7), Position(f64::from(i))))
        .collect();
    let mut properties = prefix.clone();
    properties.push(update(Some(7), Position(65.)));
    assert_eq!(
        coalesce_updates(properties),
        [update(Some(7), Position(65.))]
    );
    let mut barrier = prefix;
    barrier.push(update(None, QueueOverflow));
    assert_eq!(
        coalesce_updates(barrier),
        [update(Some(7), Position(64.)), update(None, QueueOverflow)]
    );
}

#[test]
fn exhaustive_short_batches_match_forward_model_and_are_idempotent() {
    // Every sequence of length zero through five over six symbols. Values
    // identify their input position so retaining the first occurrence fails.
    for len in 0..=5 {
        for mut code in 0..6_u32.pow(len) {
            let batch = (0..len)
                .map(|index| {
                    let n = f64::from(index);
                    let symbol = code % 6;
                    code /= 6;
                    match symbol {
                        0 => update(Some(1), Position(n)),
                        1 => update(Some(2), Position(n)),
                        2 => update(None, Volume(n)),
                        3 => update(Some(1), Volume(n)),
                        4 => update(None, Paused(index.is_multiple_of(2))),
                        _ => update(Some(1), Loaded),
                    }
                })
                .collect();
            check(batch);
        }
    }
}

fn properties(tag: u32) -> [SessionEvent; 29] {
    let f = f64::from(tag);
    let n = i64::from(tag);
    let flag = tag % 2 == 1;
    [
        Position(f),
        Duration(f),
        Seekable(flag),
        Volume(f),
        Muted(flag),
        Speed(f),
        Width(n),
        Height(n),
        VideoCodec(format!("codec-{tag}")),
        Subtitles(flag),
        SecondarySubtitles(flag),
        SubDelay(f),
        SubPos(n),
        SecondarySubPos(n),
        SubTextChanged(flag.then(|| format!("sub-{tag}"))),
        SecondarySubTextChanged(flag.then(|| format!("second-{tag}"))),
        AudioDelay(f),
        AudioBitrate(Some(u64::from(tag))),
        AudioParameters {
            track: "1".into(),
            parameters: Box::new(crate::player::AudioParameters {
                sample_rate: Some(tag),
                ..Default::default()
            }),
        },
        Rotation(n),
        SourceRotation(n),
        LoopFile(flag),
        AbStart(flag.then_some(f)),
        AbEnd(flag.then_some(f)),
        Chapter(n),
        ChaptersChanged,
        TracksChanged,
        CacheEnd(Some(f)),
        AudioDevices(vec![AudioDevice {
            name: format!("device-{tag}"),
            description: format!("Device {tag}"),
        }]),
    ]
}

fn barriers(tag: u32) -> [SessionEvent; 15] {
    let flag = tag % 2 == 1;
    [
        Seek,
        CommandReply {
            id: u64::from(tag),
            error: -3,
        },
        StepObserved {
            id: u64::from(tag),
            waiting_for_pause: flag,
        },
        Paused(flag),
        Buffering(flag),
        Hardware(format!("hw-{tag}")),
        SubtitleTrack(tag.to_string()),
        SecondarySubtitleTrack(tag.to_string()),
        Ended(flag),
        Audio(tag.to_string()),
        Loaded,
        PlaybackRestart,
        Reconfigured,
        QueueOverflow,
        Error(-13),
    ]
}

#[test]
fn every_property_coalesces_and_every_barrier_ends_the_segment() {
    // All slots must be distinct, including the two subtitle visibility properties.
    check(
        properties(1)
            .into_iter()
            .chain(properties(2))
            .map(|e| update(Some(9), e))
            .collect(),
    );
    for barrier in barriers(3) {
        check(vec![
            update(Some(1), Position(1.)),
            update(None, barrier.clone()),
            update(None, barrier),
            update(Some(1), Position(2.)),
        ]);
    }
}

#[test]
fn seeded_batches_match_forward_model_at_bitmap_and_heap_boundaries() {
    let values: Vec<_> = (1..=8).flat_map(properties).collect();
    let fences: Vec<_> = (1..=8).flat_map(barriers).collect();
    let ids = [None, Some(1), Some(2), Some(3), Some(17), Some(i64::MAX)];
    let mut seed = 0xb14f_3173_u32;
    let mut draw = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed as usize
    };
    for len in [63, 64, 65, 127, 128, 129, 1023, 1024, 1025] {
        for allow_barriers in [false, true] {
            let batch = (0..len)
                .map(|_| {
                    let id = ids[draw() % ids.len()];
                    let pool = if allow_barriers && draw().is_multiple_of(8) {
                        &fences
                    } else {
                        &values
                    };
                    update(id, pool[draw() % pool.len()].clone())
                })
                .collect();
            check(batch);
        }
    }
}
