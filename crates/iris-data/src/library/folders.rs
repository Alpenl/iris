//! The importer and live player must agree on the exact directory identity.
//! Nothing here resolves or opens a path from a profile.
use iris_base::{fs_util::new_file::checkpoint_digest, text::hex_encode};
use iris_core::history::FolderSkip;
use std::path::Path;

pub fn directory_id(profile: u64, parent: &Path) -> [u8; 32] {
    // Native bytes preserve distinct non-UTF8 directory names on Unix. A
    // path hint displayed by the UI is never part of the lookup or the DB.
    #[cfg(windows)]
    let native = {
        use std::os::windows::ffi::OsStrExt;
        parent
            .as_os_str()
            .encode_wide()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>()
    };
    #[cfg(windows)]
    let path = native.as_slice();
    #[cfg(unix)]
    let path = {
        use std::os::unix::ffi::OsStrExt;
        parent.as_os_str().as_bytes()
    };
    #[cfg(not(any(unix, windows)))]
    let path = parent.as_os_str().as_encoded_bytes();
    checkpoint_digest(&[
        b"iris/local-folder-skip/v1",
        std::env::consts::OS.as_bytes(),
        &profile.to_le_bytes(),
        path,
    ])
}

pub fn key(digest: &[u8; 32]) -> String {
    format!("folder-skip/v1/{}", hex_encode(digest))
}

pub fn encode(digest: &[u8; 32], rule: FolderSkip) -> Vec<u8> {
    let mut value = Vec::with_capacity(40);
    value.extend_from_slice(b"FS01");
    value.extend_from_slice(digest);
    value.extend_from_slice(&rule.intro_seconds.to_le_bytes());
    value.extend_from_slice(&rule.outro_seconds.to_le_bytes());
    value
}

pub fn decode(digest: &[u8; 32], bytes: &[u8]) -> Option<FolderSkip> {
    if bytes.len() != 40 || &bytes[..4] != b"FS01" || bytes[4..36] != *digest {
        return None;
    }
    Some(FolderSkip {
        intro_seconds: u16::from_le_bytes([bytes[36], bytes[37]]),
        outro_seconds: u16::from_le_bytes([bytes[38], bytes[39]]),
    })
}
