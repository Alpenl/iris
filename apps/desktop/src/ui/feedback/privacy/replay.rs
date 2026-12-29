//! Exercise the same constructor, account and feedback views as a real
//! window. Availability and opt-in are supplied only by this test module.
use super::{inspect, services};
use crate::{
    startup::Mode,
    ui::{account, feedback::diagnostics},
};
use iris_app::diagnostics::{
    Channel::{self, Errors, Usage},
    Diagnostics, Fault, Metric, Report,
    Status::{Off, On, Unavailable},
};
use std::time::Duration;

mod profiles;

const CHOICES: [[bool; 2]; 4] = [[false, false], [false, true], [true, false], [true, true]];
const CHANNELS: [Channel; 2] = [Usage, Errors];

fn events(d: &mut Diagnostics) {
    let marker = "synthetic://guest@example.invalid/fixture.mov?token=test-only";
    d.record_open(&Ok::<_, ()>(marker));
    d.record_open(&Err::<(), _>(marker));
    for fault in [
        Fault::ImageLimit,
        Fault::Decoder,
        Fault::Audio,
        Fault::Render,
        Fault::Surface,
        Fault::Surface,
        Fault::Worker,
    ] {
        d.record_error(fault);
    }
    for metric in [Metric::PlayPause, Metric::Seek, Metric::SwitchAudio] {
        d.record_usage(metric);
    }
    for millis in [187, 999, 1000, 2999, 3000, 68031] {
        d.record_usage(Metric::first_frame(Duration::from_millis(millis)));
    }
}

fn no_pending(d: &Diagnostics) {
    for channel in CHANNELS {
        assert!(
            d.preview(channel, |_| panic!("unexpected pending report"))
                .is_none()
        );
    }
}

fn window(mode: Mode, choices: [bool; 2]) -> Diagnostics {
    let mut d = diagnostics(mode);
    assert_eq!(services(mode, &d), [Unavailable; 2]);
    assert!(account::notice(mode, false, &d).contains("使用统计未启用。自动错误摘要未启用。"));
    assert!(inspect(mode, &d, |_| panic!()).1.is_none());
    for channel in CHANNELS {
        // An attempted grant before a receiver exists cannot stick.
        d.set_consent(channel, true);
        assert_eq!(d.status(channel), Unavailable);
    }
    d.record_usage(Metric::PlayPause);
    d.record_error(Fault::Worker);
    no_pending(&d);
    d.clear_local();
    for (channel, choice) in CHANNELS.into_iter().zip(choices) {
        d.set_available(channel, true);
        assert_eq!(
            d.status(channel),
            if mode == Mode::Normal {
                Off
            } else {
                Unavailable
            }
        );
        d.set_consent(channel, choice);
    }
    let expected = if mode == Mode::Normal {
        choices.map(|on| if on { On } else { Off })
    } else {
        [Unavailable; 2]
    };
    assert_eq!(services(mode, &d), expected);
    assert_eq!(CHANNELS.map(|channel| d.status(channel)), expected);
    no_pending(&d);
    d
}

#[test]
fn live_peers_never_share_a_report_even_when_their_settings_and_events_match() {
    for choices in CHOICES {
        let mut owner = window(Mode::Normal, choices);
        let mut peer = window(Mode::Normal, choices);
        for d in [&mut owner, &mut peer] {
            d.record_usage(Metric::Seek);
            d.record_error(Fault::Decoder);
        }
        let (_, local) = inspect(Mode::Normal, &owner, |s| {
            assert_eq!(s, "player decoder 1\n")
        });
        assert!(peer.export_local(local.unwrap(), |_| panic!()).is_none());
        for mode in [
            Mode::Safe,
            Mode::Private,
            #[cfg(feature = "devtools")]
            Mode::Probe,
        ] {
            let mut restricted = window(mode, choices);
            events(&mut restricted);
            no_pending(&restricted);
            let (recording, ticket) = inspect(mode, &restricted, |s| {
                assert_eq!(mode, Mode::Safe);
                assert_eq!(
                    s,
                    "player open 1\nimage image_limit 1\nplayer decoder 1\nplayer audio 1\n\
                     video render 1\nvideo surface 2\nplayer worker 1\n"
                );
            });
            assert_eq!(recording, (mode == Mode::Safe).then_some(true));
            assert_eq!(ticket.is_some(), mode == Mode::Safe);
            assert!(!account::notice(mode, false, &owner).contains("已开启"));
            assert_eq!(services(mode, &owner), [Unavailable; 2]);
            assert!(inspect(mode, &owner, |_| panic!()).1.is_none());
            for channel in CHANNELS {
                if let Some(old) = owner.preview(channel, |_| {}) {
                    assert!(restricted.publish(old, |_| panic!()).is_none());
                }
            }
            restricted.close();
            assert!(ticket.is_none_or(|p| !p.live()));
        }
        for (channel, enabled) in CHANNELS.into_iter().zip(choices) {
            let ticket = owner.preview(channel, |_| {});
            assert_eq!(ticket.is_some(), enabled);
            if let Some(ticket) = ticket {
                assert!(peer.publish(ticket, |_| panic!()).is_none());
            }
        }
        owner.close();
        no_pending(&owner);
        for (channel, enabled) in CHANNELS.into_iter().zip(choices) {
            let ticket = peer.preview(channel, |report| match (channel, report) {
                (Usage, Report::Usage { counts, .. }) => {
                    assert_eq!(counts, &[(Metric::Seek, 1)].into())
                }
                (Errors, Report::Errors { counts }) => {
                    assert_eq!(counts, &[(Fault::Decoder, 1)].into())
                }
                _ => panic!("wrong recipient"),
            });
            assert_eq!(ticket.is_some(), enabled);
        }
    }
}
