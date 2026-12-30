use super::*;

#[test]
fn no_device_capability_is_assumed_by_default() {
    let policy = OutputPolicy::default();
    assert_eq!(policy.channels, Channels::Stereo);
    assert_eq!(policy.passthrough, Passthrough::Off);
    assert!(!policy.downmix.normalize);
    assert!(!policy.downmix.lfe);
}

#[test]
fn mix_controls_bound_and_round_once_before_the_backend() {
    assert_eq!(MixLevel::new(4.55).tenths(), 46);
    assert_eq!(MixLevel::new(-0.04).tenths(), 0);
    assert_eq!(MixLevel::new(-12.9).tenths(), -120);
    assert_eq!(MixLevel::new(f64::MAX).tenths(), 120);
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(MixLevel::new(value), MixLevel::default());
    }
}

#[test]
fn stale_or_foreign_choices_never_resolve_by_index_alone() {
    let choice = DeviceChoice {
        revision: 6,
        index: 1,
    };
    let state = OutputSnapshot {
        devices: vec![
            OutputDevice {
                fingerprint: None,
                choice: DeviceChoice {
                    revision: 6,
                    index: 0,
                },
                label: String::new(),
            },
            OutputDevice {
                fingerprint: None,
                choice,
                label: "Speakers".into(),
            },
        ]
        .into(),
        ..OutputSnapshot::default()
    };
    assert!(state.contains(choice));
    assert!(!state.contains(DeviceChoice {
        revision: 5,
        ..choice
    }));
    assert!(!state.contains(DeviceChoice { index: 2, ..choice }));
    assert!(!format!("{state:?}").contains("Speakers"));
}
