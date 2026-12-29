use super::devices::Devices;
use iris_base::bounded_json::decode;
use serde_json::Value;

/// mpv's string representation of audio-device-list is a JSON array. Do
/// not keep untrusted names around after a failed or ambiguous refresh.
pub(super) fn update(devices: &mut Devices, raw: &str) -> bool {
    let rows = decode::<Value>(raw.as_bytes(), 1 << 20).unwrap_or(Value::Null);
    devices.replace(rows.as_array().into_iter().flatten().map(|row| {
        let field = |key: &str| row.get(key).and_then(Value::as_str).unwrap_or("");
        (field("name"), field("description"))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_or_ambiguous_lists_revoke_cached_tokens_but_keep_automatic() {
        let mut devices = Devices::default();
        for invalid in [
            "",
            "{}",
            r#"[{"name":"wasapi/A","name":"wasapi/B"}]"#,
            "[false]",
        ] {
            assert!(update(
                &mut devices,
                r#"[{"name":"wasapi/A","description":"Speaker"}]"#
            ));
            let token = devices.menu[1].choice;
            assert!(update(&mut devices, invalid));
            assert_eq!(devices.menu.len(), 1);
            assert_eq!(devices.resolve(token), None);
            assert_eq!(devices.resolve(devices.menu[0].choice), Some("auto"));
        }
    }
}
