use super::*;
mod streams;

const LABELED: &str = r#"{"pixelformat":"yuv420p10","primaries":"bt.2020","gamma":"pq","colormatrix":"bt.2020-ncl","colorlevels":"full"}"#;

fn bind(data: &mut Observation, track: u32) -> u64 {
    data.select(Some(track));
    assert!(data.snapshot(true).is_none());
    data.subscribe(|_| true);
    data.subscription.unwrap()
}

#[test]
fn fresh_map_replaces_every_old_field_and_ignores_private_strings() {
    let mut data = Observation::default();
    let id = bind(&mut data, 1);
    data.receive(id, &Value::Str(LABELED.into()));
    assert!(data.changed());
    let tagged = data.snapshot(true).unwrap();
    assert_eq!(tagged.pixel_format, Some("yuv420p10"));
    assert_eq!(tagged.primaries, Some("bt.2020"));
    assert_eq!(tagged.transfer, Some("pq"));
    assert_eq!(tagged.matrix, Some("bt.2020-ncl"));
    assert_eq!(tagged.range, Some("full"));
    assert!(!data.changed());
    data.receive(id, &Value::Str(LABELED.into()));
    assert!(!data.changed());
    assert!(Arc::ptr_eq(&tagged, &data.snapshot(true).unwrap()));
    let partial = r#"{"pixelformat":"videotoolbox","hw-pixelformat":"nv12","primaries":"auto","gamma":"pq\nname","colormatrix":"unknown","colorlevels":"path","title":"private"}"#;
    data.receive(id, &Value::Str(partial.into()));
    assert!(data.changed());
    let fresh = data.snapshot(true).unwrap();
    assert!(tagged.same_track(&fresh));
    assert_eq!(fresh.pixel_format, Some("nv12"));
    assert_eq!(fresh.primaries, None);
    assert_eq!(fresh.transfer, None);
    assert_eq!(fresh.matrix, None);
    assert_eq!(fresh.range, None);
    assert!(data.snapshot(false).is_none());
}

#[test]
fn leaving_and_reselecting_a_track_cannot_revive_its_color_or_review_identity() {
    let mut data = Observation::default();
    let first = bind(&mut data, 3);
    let report = Value::Str(LABELED.into());
    data.receive(first, &report);
    let old = data.snapshot(true).unwrap();
    assert_eq!(data.select(Some(3)), None);
    data.subscribe(|_| panic!("duplicate vid"));
    assert_eq!(data.select(Some(4)), Some(first));
    assert!(data.changed());
    data.receive(first, &report);
    assert!(data.snapshot(true).is_none());
    let other = bind(&mut data, 4);
    assert_ne!(first, other);
    data.receive(first, &report);
    assert!(data.snapshot(true).is_none());
    data.receive(other, &report);
    assert!(!old.same_track(&data.snapshot(true).unwrap()));
    assert_eq!(data.select(None), Some(other));
    data.receive(other, &report);
    assert!(data.snapshot(true).is_none());
    let again = bind(&mut data, 3);
    data.receive(first, &report);
    assert!(data.snapshot(true).is_none());
    data.receive(again, &report);
    assert!(!old.same_track(&data.snapshot(true).unwrap()));
}

#[test]
fn malformed_unavailable_or_unsupported_color_never_reuses_a_snapshot() {
    let mut data = Observation::default();
    let id = bind(&mut data, 1);
    for value in [
        Value::None,
        Value::Flag(true),
        Value::Str("not a map".into()),
        Value::Str(r#"{"gamma":"auto","primaries":7,"colorlevels":null}"#.into()),
        Value::Str(format!(
            r#"{{"title":"{}","gamma":"pq"}}"#,
            "x".repeat(8192)
        )),
    ] {
        data.receive(id, &Value::Str(LABELED.into()));
        assert!(data.snapshot(true).is_some());
        data.receive(id, &value);
        assert!(data.changed());
        assert!(data.snapshot(true).is_none());
    }
    data.select(Some(2));
    data.subscribe(|_| false);
    data.subscribe(|_| panic!("unavailable capability retried per frame"));
    assert!(data.snapshot(true).is_none());
    data.revision = u64::MAX;
    data.select(Some(3));
    data.subscribe(|_| panic!("id cannot wrap"));
    assert!(data.subscription.is_none());
}
