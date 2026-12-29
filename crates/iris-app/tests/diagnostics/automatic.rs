//! M4-2c/d. Exercise the real consent and one-shot handoff at a small
//! receiver budget. The display strings below are assertions, not a protocol.
use iris_app::diagnostics::{
    Channel::{self, Errors, Usage},
    Diagnostics, Fault, Metric, Report, Scope, Status,
};
use std::time::Duration;

#[derive(Debug, PartialEq, Eq)]
enum Rejected {
    Fields,
    Limit,
    ReplyLost,
}

#[derive(Default)]
struct Collector {
    day: u16,
    records: Vec<(u16, Channel, String)>,
}

impl Collector {
    fn receive(&mut self, endpoint: Channel, report: Report<'_>) -> Result<(), Rejected> {
        // Deliberately small synthetic limit, independent of the client's
        // saturating counters. A rejected batch is never partially retained.
        fn check<'a>(counts: impl Iterator<Item = &'a u16>) -> Result<(), Rejected> {
            let mut units = 0u32;
            for &count in counts {
                if count == 0 {
                    return Err(Rejected::Fields);
                }
                units += u32::from(count);
            }
            match units {
                0 => Err(Rejected::Fields),
                1..=3 => Ok(()),
                _ => Err(Rejected::Limit),
            }
        }
        let (lifetime, visible) = match (endpoint, report) {
            (
                Usage,
                Report::Usage {
                    version,
                    platform,
                    counts,
                },
            ) if version == env!("CARGO_PKG_VERSION") && platform == std::env::consts::OS => {
                check(counts.values())?;
                (30, format!("{version} {platform} {counts:?}"))
            }
            (Errors, Report::Errors { counts }) => {
                check(counts.values())?;
                let lines = counts
                    .iter()
                    .map(|(fault, n)| format!("{} {} {n}", fault.category(), fault.code()))
                    .collect::<Vec<_>>();
                (7, lines.join("\n"))
            }
            _ => return Err(Rejected::Fields),
        };
        self.records.push((self.day + lifetime, endpoint, visible));
        Ok(())
    }

    fn advance(&mut self, days: u16) {
        self.day += days;
        self.records.retain(|(expires, _, _)| self.day < *expires);
    }
}

fn configured() -> Diagnostics {
    let mut d = Diagnostics::new(Scope::Normal);
    for channel in [Usage, Errors] {
        d.set_available(channel, true);
        assert_eq!(d.status(channel), Status::Off);
    }
    d
}

fn sample(d: &mut Diagnostics) {
    let path = "synthetic://example.invalid/guest/private.mov?token=synthetic";
    d.record_open(&Ok::<_, ()>(path));
    d.record_open(&Err::<(), _>(path));
}

#[test]
fn only_the_opted_in_channel_is_received_without_source_data() {
    for channel in [Usage, Errors] {
        let mut d = configured();
        let mut receiver = Collector::default();
        sample(&mut d);
        d.set_consent(channel, true);
        sample(&mut d);
        for millis in [501, 3010] {
            d.record_usage(Metric::first_frame(Duration::from_millis(millis)));
        }
        d.record_error(Fault::Surface);
        let other = if channel == Usage { Errors } else { Usage };
        assert!(d.preview(other, |_| panic!()).is_none());
        let ticket = d.preview(channel, |_| {}).unwrap();
        assert!(receiver.records.is_empty());
        assert_eq!(
            d.publish(ticket, |r| receiver.receive(channel, r)),
            Some(Ok(()))
        );
        let (days, body) = match channel {
            Usage => (
                30,
                format!(
                    "{} {} {{Open: 1, FirstFrameUnderOneSecond: 1, FirstFrameAtLeastThreeSeconds: 1}}",
                    env!("CARGO_PKG_VERSION"),
                    std::env::consts::OS
                ),
            ),
            Errors => (7, "player open 1\nvideo surface 1".to_string()),
        };
        assert_eq!(receiver.records, [(days, channel, body)]);
        receiver.advance(days - 1);
        assert_eq!(receiver.records.len(), 1);
        receiver.advance(1);
        assert!(receiver.records.is_empty());
    }
}

#[test]
fn receiver_refuses_cross_channel_reports_empty_heartbeats_and_extra_identity() {
    let mut receiver = Collector::default();
    let mut d = configured();
    d.set_consent(Usage, true);
    d.set_consent(Errors, true);
    sample(&mut d);
    for (channel, wrong) in [(Usage, Errors), (Errors, Usage)] {
        let ticket = d.preview(channel, |_| {}).unwrap();
        assert_eq!(
            d.publish(ticket, |r| receiver.receive(wrong, r)),
            Some(Err(Rejected::Fields))
        );
    }
    assert_eq!(
        receiver.receive(
            Errors,
            Report::Errors {
                counts: &Default::default()
            }
        ),
        Err(Rejected::Fields)
    );
    assert_eq!(
        receiver.receive(
            Usage,
            Report::Usage {
                version: env!("CARGO_PKG_VERSION"),
                platform: "synthetic-device-id",
                counts: &[(Metric::Open, 1)].into(),
            }
        ),
        Err(Rejected::Fields)
    );
    assert!(receiver.records.is_empty());
}

#[test]
fn rejected_and_uncertain_batches_are_not_retried_or_added_to_later_events() {
    for channel in [Usage, Errors] {
        let mut d = configured();
        let mut receiver = Collector::default();
        d.set_consent(channel, true);
        for _ in 0..4 {
            sample(&mut d);
        }
        let excess = d.preview(channel, |_| {}).unwrap();
        assert_eq!(
            d.publish(excess, |r| receiver.receive(channel, r)),
            Some(Err(Rejected::Limit))
        );
        assert!(receiver.records.is_empty());
        assert!(d.preview(channel, |_| panic!()).is_none());

        sample(&mut d);
        let ticket = d.preview(channel, |_| {}).unwrap();
        let replay = d.preview(channel, |_| {}).unwrap();
        assert_eq!(
            d.publish(ticket, |r| {
                receiver.receive(channel, r)?;
                Err::<(), _>(Rejected::ReplyLost)
            }),
            Some(Err(Rejected::ReplyLost))
        );
        assert!(d.publish(replay, |_| panic!()).is_none());
        assert!(d.preview(channel, |_| panic!()).is_none());
        assert_eq!(receiver.records.len(), 1);
        assert!(receiver.records[0].2.ends_with(if channel == Usage {
            "{Open: 1}"
        } else {
            "player open 1"
        }));
    }
}

#[test]
fn stop_restart_and_recipient_changes_never_replay_a_previous_interval() {
    for channel in [Usage, Errors] {
        let mut receiver = Collector::default();
        let mut d = configured();
        d.set_consent(channel, true);
        sample(&mut d);
        let revoked = d.preview(channel, |_| {}).unwrap();
        d.set_consent(channel, false);
        sample(&mut d);
        d.set_consent(channel, true);
        assert!(d.preview(channel, |_| panic!()).is_none());
        sample(&mut d);
        assert!(
            d.publish(revoked, |r| receiver.receive(channel, r))
                .is_none()
        );
        let old_recipient = d.preview(channel, |_| {}).unwrap();
        d.set_available(channel, false);
        sample(&mut d);
        d.set_available(channel, true);
        assert_eq!(d.status(channel), Status::Off);
        d.set_consent(channel, true);
        sample(&mut d);
        assert!(
            d.publish(old_recipient, |r| receiver.receive(channel, r))
                .is_none()
        );
        let old_process = d.preview(channel, |_| {}).unwrap();
        drop(d);
        let mut restarted = configured();
        sample(&mut restarted);
        restarted.set_consent(channel, true);
        assert!(restarted.preview(channel, |_| panic!()).is_none());
        sample(&mut restarted);
        assert!(
            restarted
                .publish(old_process, |r| receiver.receive(channel, r))
                .is_none()
        );
        assert!(receiver.records.is_empty());
        let current = restarted.preview(channel, |_| {}).unwrap();
        assert_eq!(
            restarted.publish(current, |r| receiver.receive(channel, r)),
            Some(Ok(()))
        );
        assert_eq!(receiver.records.len(), 1);
    }
}
