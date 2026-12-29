//! Replay worker event ordering without opening an audio device.
use super::*;
use iris_core::audio_output::MixLevel;

fn pcm() -> AudioOutput {
    let mut output = AudioOutput::default();
    let now = Instant::now();
    for (name, value) in [
        ("audio-device", Value::Str("auto".into())),
        ("current-ao", Value::Str("wasapi".into())),
        ("audio-out-params/channels", Value::Str("stereo".into())),
        ("audio-out-params/samplerate", Value::Int(48000)),
        ("audio-out-params/format", Value::Str("float".into())),
    ] {
        output.observe(
            &Event::PropertyChange {
                id: 1,
                name: name.into(),
                value,
            },
            now,
        );
    }
    output
}

fn voice() -> AudioEffects {
    AudioEffects {
        equalizer: Equalizer::Voice,
        gain: MixLevel::new(3.5),
    }
}

fn read(id: u64, name: &str, value: Value) -> Event {
    Event::GetPropertyReply {
        id,
        name: name.into(),
        error: 0,
        value,
    }
}

fn run(
    output: &mut AudioOutput,
    now: Instant,
    base: u64,
    af: &mut String,
    reject: bool,
) -> Progress {
    for serial in base..base + 20 {
        let mut reply = None;
        let result = output.advance_effects(serial, true, now, |op, route| {
            reply = Some(match op {
                EffectOp::Read => read(serial, "af", Value::Str(af.clone())),
                EffectOp::Write(graph) => {
                    *af = graph;
                    Event::CommandReply {
                        id: serial,
                        error: if reject { -10 } else { 0 },
                    }
                }
                EffectOp::Verify(Operation::Read(field)) => {
                    let value = match field {
                        Field::Driver => Value::Str("wasapi".into()),
                        Field::Layout => Value::Str("stereo".into()),
                        Field::Rate => Value::Int(48000),
                        Field::Format => Value::Str("float".into()),
                        Field::Clock => Value::Double(0.125),
                        _ => Value::Str(route.option(field)),
                    };
                    read(serial, field.name(), value)
                }
                EffectOp::Verify(_) => panic!("PCM verification must be read-only"),
            });
            true
        });
        if result != Progress::Sent {
            return result;
        }
        output.observe(&reply.unwrap(), now);
    }
    panic!("unbounded effect verification")
}

#[test]
fn presets_are_static_and_default_clears_the_owned_graph() {
    let mut output = pcm();
    let device = output.snapshot().selected.unwrap();
    let now = Instant::now();
    let mut af = String::new();
    for (i, (equalizer, filter)) in [
        (Equalizer::Voice, "highpass=f=100"),
        (Equalizer::BassBoost, "equalizer=f=80"),
        (Equalizer::Cinema, "equalizer=f=10000"),
        (Equalizer::LateNight, "dynaudnorm=f=150"),
        (Equalizer::Flat, "volume=3.5dB"),
    ]
    .into_iter()
    .enumerate()
    {
        let effects = AudioEffects {
            equalizer,
            ..voice()
        };
        assert!(output.begin_effects(device, effects, now));
        assert_eq!(
            run(&mut output, now, 2 + i as u64 * 20, &mut af, false),
            Progress::Applied
        );
        assert_eq!(output.snapshot().effects, effects);
        assert!(af.contains(filter) && af.contains("volume=3.5dB"));
    }
    assert!(output.begin_effects(device, AudioEffects::default(), now));
    assert_eq!(
        run(&mut output, now, 130, &mut af, false),
        Progress::Applied
    );
    assert!(af.is_empty());
}

#[test]
fn foreign_filters_and_unconfirmed_routes_are_never_replaced() {
    let now = Instant::now();
    let mut output = pcm();
    let device = output.snapshot().selected.unwrap();
    assert!(!AudioOutput::default().begin_effects(device, voice(), now));
    assert!(output.begin_effects(device, voice(), now));
    let mut af = String::from("@marker:lavfi=[astats]");
    assert_eq!(run(&mut output, now, 2, &mut af, false), Progress::Rejected);
    assert_eq!(af, "@marker:lavfi=[astats]");
    assert_eq!(output.snapshot().effects, AudioEffects::default());
    output.committed.policy.passthrough = Passthrough::All;
    assert!(!output.begin_effects(device, voice(), now));
}

#[test]
fn a_failed_edit_verifies_the_restore_before_retaining_the_previous_preset() {
    let mut output = pcm();
    let device = output.snapshot().selected.unwrap();
    let now = Instant::now();
    let mut af = String::new();
    assert!(output.begin_effects(device, voice(), now));
    assert_eq!(run(&mut output, now, 2, &mut af, false), Progress::Applied);
    let previous = af.clone();
    assert!(output.begin_effects(device, AudioEffects::default(), now));
    assert_eq!(run(&mut output, now, 30, &mut af, true), Progress::Wait);
    assert_eq!(output.snapshot().status, OutputStatus::Restoring);
    assert_eq!(
        run(&mut output, now, 60, &mut af, false),
        Progress::Rejected
    );
    assert_eq!(af, previous);
    assert_eq!(output.snapshot().effects, voice());
    assert_eq!(output.snapshot().status, OutputStatus::Ready);
}

#[test]
fn wrong_receipt_cannot_authorize_a_write_or_unlock_a_late_one() {
    let mut output = pcm();
    let device = output.snapshot().selected.unwrap();
    let now = Instant::now();
    assert!(output.begin_effects(device, voice(), now));
    assert_eq!(
        output.advance_effects(2, true, now, |op, _| matches!(op, EffectOp::Read)),
        Progress::Sent
    );
    output.observe(&read(1, "af", Value::Str(String::new())), now);
    assert_eq!(
        output.advance_effects(3, true, now, |_, _| panic!()),
        Progress::Wait
    );
    output.observe(&read(2, "af", Value::Str(String::new())), now);
    assert_eq!(
        output.advance_effects(3, true, now, |op, _| matches!(op, EffectOp::Write(_))),
        Progress::Sent
    );
    output.observe(&Event::CommandReply { id: 4, error: 0 }, now);
    assert_eq!(
        output.advance_effects(4, true, now + Duration::from_secs(4), |_, _| panic!()),
        Progress::Retire
    );
}

#[test]
fn confirmation_requires_the_whole_filter_and_disallows_a_foreign_tail() {
    let effects = voice();
    let spec = graph_spec(effects);
    let graph = effect_graph(effects);
    assert!(confirmed_graph(effects, &spec));
    assert!(confirmed_graph(
        effects,
        &format!("@iris-effects:lavfi=graph=%{}%{graph}", graph.len())
    ));
    assert!(!confirmed_graph(
        effects,
        &format!("{spec},lavfi=[volume=9dB]")
    ));
    assert!(!confirmed_graph(AudioEffects::default(), &spec));
}

#[test]
fn locked_engine_accepts_effect_specs_on_the_null_sink() {
    // Exercise native option parsing only. No hardware route is selected.
    let client = super::super::open(0.into()).unwrap();
    for effects in [voice(), AudioEffects::default()] {
        client
            .command(&["set", "af", &graph_spec(effects)])
            .unwrap();
        let text = client.get_property_string("af").unwrap();
        assert!(confirmed_graph(effects, &text));
    }
}

#[test]
fn removal_after_a_filter_write_preserves_reselection_after_the_restore() {
    let mut output = pcm();
    let device = output.snapshot().selected.unwrap();
    let now = Instant::now();
    assert!(output.begin_effects(device, voice(), now));
    let mut af = String::new();
    assert_eq!(run(&mut output, now, 2, &mut af, true), Progress::Wait);
    output.observe(
        &Event::PropertyChange {
            id: 21,
            name: "current-ao".into(),
            value: Value::None,
        },
        now,
    );
    assert_eq!(
        run(&mut output, now, 30, &mut af, false),
        Progress::Rejected
    );
    let recovered = output.snapshot();
    assert!(af.is_empty());
    assert_eq!(recovered.status, OutputStatus::Reselect);
    assert!(recovered.actual.is_none() && recovered.selected.is_none());
    assert!(recovered.menu().is_some());
    assert!(!output.busy());
}
