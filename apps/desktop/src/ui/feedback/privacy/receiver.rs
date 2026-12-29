//! A closed synthetic fixture for devtools and profile regression tests.
//! No external adapter, persistent identity or input from the player.
use iris_app::diagnostics::{
    Channel::{self, Errors, Usage},
    Diagnostics, Fault, Metric, Report,
};
use iris_base::bounded_json;
use serde_json::{Value, json};
use std::{collections::BTreeMap, time::Duration};

pub(super) fn events(d: &mut Diagnostics) {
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

pub(super) const LIMIT: usize = 1024;

pub(super) fn capture(report: Report<'_>) -> Option<Vec<u8>> {
    // Destructure every field. Extra identifiers and new metrics must not
    // silently disappear in an adapter that only projects expected fields.
    let body = match report {
        Report::Usage {
            version,
            platform,
            counts,
        } => {
            let mut metrics = BTreeMap::new();
            for (key, count) in counts {
                let name = match key {
                    Metric::Open => "open",
                    Metric::PlayPause => "play_pause",
                    Metric::Seek => "seek",
                    Metric::SwitchAudio => "switch_audio",
                    Metric::FirstFrameUnderOneSecond => "under_1s",
                    Metric::FirstFrameOneToThreeSeconds => "1s_to_3s",
                    Metric::FirstFrameAtLeastThreeSeconds => "at_least_3s",
                };
                if metrics.insert(name, *count).is_some() {
                    return None;
                }
            }
            json!({"version": version, "platform": platform, "counts": metrics})
        }
        Report::Errors { counts } => {
            let errors: Vec<_> = counts.iter().map(|(fault, count)| {
                json!({"category": fault.category(), "code": fault.code(), "count": count})
            }).collect();
            json!({"errors": errors})
        }
    };
    bounded_json::encode(&body, LIMIT).ok()
}

// A separate oracle for each recipient. Compare complete decoded values
// rather than searching for a short list of forbidden strings.
pub(super) fn receive(channel: Channel, body: &[u8]) -> bool {
    let expected = match channel {
        Usage => json!({
            "version": env!("CARGO_PKG_VERSION"), "platform": std::env::consts::OS,
            "counts": {
                "open": 1, "play_pause": 1, "seek": 1, "switch_audio": 1,
                "under_1s": 2, "1s_to_3s": 2, "at_least_3s": 2
            }
        }),
        Errors => json!({"errors": [
            {"category":"player","code":"open","count":1},
            {"category":"image","code":"image_limit","count":1},
            {"category":"player","code":"decoder","count":1},
            {"category":"player","code":"audio","count":1},
            {"category":"video","code":"render","count":1},
            {"category":"video","code":"surface","count":2},
            {"category":"player","code":"worker","count":1}
        ]}),
    };
    bounded_json::decode::<Value>(body, LIMIT).is_ok_and(|value| value == expected)
}
