use iris_base::{
    bounded_json::decode, fs_util::new_file::content_sha256, text::has_control_or_bidi,
};
use iris_core::audio_output::{DeviceChoice, OutputDevice};
use serde_json::Value;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

const MAX_ROWS: usize = 64;
const MAX_FIELD: usize = 4 * 1024;

fn clean(value: &str) -> bool {
    !value.trim().is_empty()
        && value.len() <= MAX_FIELD
        && !has_control_or_bidi(value)
        && !value.contains(['\u{2028}', '\u{2029}', '\u{fffd}'])
}

pub(super) fn usable_driver(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        && !matches!(name, "null" | "pcm")
}

/// Only names obtained from this player's menu can enter a native command.
/// Labels are for presentation, never for matching or restoration.
pub(super) struct Devices {
    names: Vec<String>,
    pub(super) menu: Arc<[OutputDevice]>,
}

impl Default for Devices {
    fn default() -> Self {
        let mut devices = Self {
            names: Vec::new(),
            menu: Arc::default(),
        };
        devices.replace(std::iter::empty());
        devices
    }
}

impl Devices {
    pub(super) fn resolve(&self, token: DeviceChoice) -> Option<&str> {
        let i = usize::from(token.index);
        (self.menu.get(i)?.choice == token).then(|| self.names[i].as_str())
    }

    pub(super) fn match_saved(&self, digest: [u8; 32]) -> Option<&str> {
        let mut matches = self
            .menu
            .iter()
            .filter(|row| row.fingerprint == Some(digest));
        let row = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        self.resolve(row.choice)
    }

    pub(super) fn find(&self, name: &str) -> Option<DeviceChoice> {
        self.names
            .iter()
            .position(|id| id == name)
            .map(|i| self.menu[i].choice)
    }

    /// mpv's string representation of audio-device-list is a JSON array. Do
    /// not keep untrusted names around after a failed or ambiguous refresh.
    pub(super) fn update_json(&mut self, raw: &str) -> bool {
        let rows = decode::<Value>(raw.as_bytes(), 1 << 20).unwrap_or(Value::Null);
        self.replace(rows.as_array().into_iter().flatten().map(|row| {
            let field = |key: &str| row.get(key).and_then(Value::as_str).unwrap_or("");
            (field("name"), field("description"))
        }))
    }

    pub(super) fn replace<'a>(&mut self, rows: impl Iterator<Item = (&'a str, &'a str)>) -> bool {
        let mut names = vec![String::from("auto")];
        let mut labels = vec![String::new()];
        for (name, label) in rows.take(MAX_ROWS) {
            let driver = name.split('/').next().unwrap_or_default();
            if name == "auto"
                || !usable_driver(driver)
                || !clean(name)
                || name.trim() != name
                || names.iter().any(|id| id == name)
            {
                continue;
            }
            names.push(name.to_owned());
            labels.push(if clean(label) {
                label.trim().to_owned()
            } else {
                String::new()
            });
        }
        if self.names == names && self.menu.iter().map(|row| &row.label).eq(&labels) {
            return false;
        }
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let Ok(revision) =
            NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        else {
            self.names.clear();
            self.menu = Arc::default();
            return true;
        };
        self.names = names;
        self.menu = labels
            .into_iter()
            .enumerate()
            .map(|(index, label)| OutputDevice {
                fingerprint: (index != 0).then(|| content_sha256(self.names[index].as_bytes())),
                choice: DeviceChoice {
                    revision,
                    index: index as u8,
                },
                label,
            })
            .collect();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_names_and_revisions_disambiguate_stale_duplicate_and_hostile_rows() {
        let mut devices = Devices::default();
        let rows = [
            ("auto", "automatic"),
            ("wasapi/A", "Speakers"),
            ("wasapi/A", "Duplicate"),
            ("wasapi/B", "Speakers"),
            ("wasapi/\u{202e}bad", "Looks safe"),
            ("wasapi/C", "Hidden\u{200f}"),
            ("null", "Null"),
            ("pcm/file", "File"),
        ];
        assert!(devices.replace(rows.into_iter()));
        assert_eq!(devices.menu.len(), 4);
        assert_eq!(devices.menu[3].label, "");
        let old = devices.menu[2].choice;
        assert_eq!(devices.resolve(old), Some("wasapi/B"));
        assert!(!devices.replace(rows.into_iter()));
        let mut other = Devices::default();
        other.replace(rows.into_iter());
        assert_eq!(other.resolve(old), None);
        devices.replace([("wasapi/B", "Speakers"), ("wasapi/A", "Speakers")].into_iter());
        assert_eq!(devices.resolve(old), None);
        assert_eq!(devices.find("wasapi/B").unwrap().index, 1);
        devices.replace(rows.into_iter());
        assert_eq!(devices.resolve(old), None);
    }

    #[test]
    fn count_and_metadata_limits_never_truncate_a_native_identifier() {
        let mut devices = Devices::default();
        let oversized = format!("alsa/{}", "x".repeat(MAX_FIELD));
        let names = (0..100).map(|n| format!("alsa/{n}")).collect::<Vec<_>>();
        devices.replace(
            std::iter::once((oversized.as_str(), "bad"))
                .chain(names.iter().map(|name| (name.as_str(), "name"))),
        );
        assert_eq!(devices.menu.len(), MAX_ROWS);
        assert_eq!(devices.find(&oversized), None);
        assert_eq!(devices.find("alsa/63"), None);
    }

    #[test]
    fn missing_or_ambiguous_lists_revoke_cached_tokens_but_keep_automatic() {
        let mut devices = Devices::default();
        for invalid in [
            "",
            "{}",
            r#"[{"name":"wasapi/A","name":"wasapi/B"}]"#,
            "[false]",
        ] {
            assert!(devices.update_json(r#"[{"name":"wasapi/A","description":"Speaker"}]"#));
            let token = devices.menu[1].choice;
            assert!(devices.update_json(invalid));
            assert_eq!(devices.menu.len(), 1);
            assert_eq!(devices.resolve(token), None);
            assert_eq!(devices.resolve(devices.menu[0].choice), Some("auto"));
        }
    }
}

#[test]
fn remembered_device_is_matched_in_the_new_menu_never_by_index_or_display_text() {
    let mut devices = Devices::default();
    devices.replace([("wasapi/one", "USB"), ("wasapi/two", "USB")].into_iter());
    let key = devices.menu[1].fingerprint.unwrap();
    let stale = devices.menu[1].choice;
    assert_eq!(devices.menu[0].fingerprint, None);
    devices.replace([("wasapi/two", "USB"), ("wasapi/one", "Renamed")].into_iter());
    assert_eq!(devices.resolve(stale), None);
    assert_eq!(devices.match_saved(key), Some("wasapi/one"));
    devices.replace([("wasapi/two", "USB")].into_iter());
    assert_eq!(devices.match_saved(key), None);
}
