//! Paths are data only. Never reparse this frame as CLI options, a URL,
//! a playlist, a directory listing or a command.
#[cfg(not(windows))]
use crate::startup::recheck_media;
use iris_app::{LocalBatch, LocalInput};
use std::path::Path;

const LIMIT: usize = 32;

#[cfg(windows)]
fn recheck_media(path: &Path) -> bool {
    super::windows::local(path) && crate::startup::recheck_media(path)
}

pub(super) fn encode(batch: &LocalBatch) -> Option<Vec<u8>> {
    let items = batch.items();
    if batch.start_row() != Some(0) || items.len() > LIMIT {
        return None;
    }
    let mut body = Vec::new();
    for item in items {
        let path = item.path()?;
        if !item.intent().can_play() || !path.is_absolute() || !recheck_media(path) {
            return None;
        }
        if !body.is_empty() {
            body.push(0);
        }
        let bytes = path.to_str()?.as_bytes();
        if bytes.len() > super::transport::MAX_PAYLOAD.saturating_sub(body.len()) {
            return None;
        }
        body.extend_from_slice(bytes);
    }
    Some(body)
}

pub(super) fn decode(bytes: &[u8]) -> Option<LocalBatch> {
    let mut files = Vec::new();
    for entry in std::str::from_utf8(bytes).ok()?.split('\0') {
        let path = Path::new(entry);
        if files.len() == LIMIT || !path.is_absolute() || !recheck_media(path) {
            return None;
        }
        files.push(LocalInput::File(path.to_owned()));
    }
    Some(LocalBatch::route(files))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[cfg(all(windows, not(feature = "devtools")))]
    #[test]
    fn missing_read_only_and_released_profiles_do_not_dial() {
        use crate::startup::{Mode, Scope, forward, parse_with_profile};
        use iris_data::{Profile, ProfileMode};
        use std::{ffi::OsString, io::ErrorKind};

        let room = tempfile::tempdir().unwrap();
        let parent = room.path().canonicalize().unwrap();
        let path = parent.join("sample.wav");
        fs::write(&path, b"RIFF").unwrap();
        let batch = LocalBatch::route([LocalInput::File(path)]);
        assert!(encode(&batch).is_some());
        let args = [
            OsString::from("--profile-dir"),
            parent.clone().into_os_string(),
        ];
        let (_, request) = parse_with_profile(args.into_iter()).unwrap();
        let scope = Scope::acquire(Mode::Normal)
            .unwrap()
            .select(request, &[])
            .unwrap();
        assert!(forward::send(&scope, &batch).is_none());
        let owner = Profile::create(&parent, ProfileMode::Normal, false).unwrap();
        let reopen = || Profile::reopen(&parent, ProfileMode::Normal, false);
        assert!(matches!(reopen(), Err(e) if e.kind() == ErrorKind::WouldBlock));
        let marker = owner.root().unwrap().join("profile.id");
        let original = marker.metadata().unwrap().permissions();
        let mut protected = original.clone();
        protected.set_readonly(true);
        fs::set_permissions(&marker, protected).unwrap();
        let refused = matches!(reopen(), Err(e) if e.kind() == ErrorKind::PermissionDenied);
        let skipped = forward::send(&scope, &batch).is_none();
        fs::set_permissions(marker, original).unwrap();
        assert!(refused && skipped);
        drop(owner);
        assert!(forward::send(&scope, &batch).is_none());
        scope.finish().unwrap();
    }

    #[test]
    fn only_a_complete_local_media_gesture_can_cross_processes() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let path = root.join("中文 file.wav");
        fs::write(&path, b"RIFF").unwrap();
        let batch = LocalBatch::route([LocalInput::File(path.clone())]);
        let bytes = encode(&batch).unwrap();
        assert_eq!(decode(&bytes).unwrap().playback(), Some(path.as_path()));
        for invalid in [
            "--quit",
            "https://example.invalid/video.mp4",
            "",
            "file:///a.wav",
        ] {
            assert!(decode(invalid.as_bytes()).is_none());
            let mut mixed = bytes.clone();
            mixed.push(0);
            mixed.extend_from_slice(invalid.as_bytes());
            assert!(decode(&mixed).is_none());
        }
        let mut many = Vec::new();
        for _ in 0..=LIMIT {
            if !many.is_empty() {
                many.push(0);
            }
            many.extend_from_slice(&bytes);
        }
        assert!(decode(&many).is_none());
        fs::write(&path, b"#EXTM3U\nhttps://example.invalid").unwrap();
        assert!(decode(&bytes).is_none());
        assert!(encode(&batch).is_none());
    }
}
