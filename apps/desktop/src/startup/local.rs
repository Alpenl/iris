//! Only the desktop inspects local files. Never pass a URL, a directory,
//! a device or an unreadable pathname to the playback worker.
use iris_app::{LocalBatch, LocalInput, OpenIntent, Player, file_intent};
use iris_base::fs_util::{is_symlink_or_reparse, open_regular_file};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};
use url::Url;

#[path = "sidecar.rs"]
mod sidecar;

pub enum Selection {
    Paths(Vec<PathBuf>),
    Urls(Vec<String>),
    /// CLI paths and local URLs, with the first literal argument's index.
    Arguments(Vec<PathBuf>, usize),
}

impl Selection {
    pub fn prepare(self) -> LocalBatch {
        match self {
            Self::Paths(paths) => prepare(paths.into_iter().map(Some)),
            Self::Urls(urls) => prepare(urls.iter().map(|url| file_url(url))),
            Self::Arguments(paths, literal) => {
                prepare(paths.into_iter().enumerate().map(|(index, path)| {
                    if index < literal
                        && let Some(raw) = path.to_str().filter(|s| s.contains("://"))
                    {
                        return file_url(raw);
                    }
                    Some(path)
                }))
            }
        }
    }
}

fn prepare(paths: impl Iterator<Item = Option<PathBuf>>) -> LocalBatch {
    // Bound directory expansion across the entire gesture. Explicit arguments
    // retain their own rows, even when earlier folders exhaust the budget.
    let mut remaining = 256;
    let mut inputs = Vec::new();
    for path in paths {
        let Some(path) = path.as_deref().and_then(resolve) else {
            inputs.push(LocalInput::Unreadable);
            continue;
        };
        if path.is_dir() {
            list_directory(path, &mut inputs, &mut remaining);
        } else if readable(&path) {
            inputs.push(LocalInput::File(path));
        } else {
            inputs.push(LocalInput::Unreadable);
        }
    }
    LocalBatch::route(inputs)
}

fn file_url(raw: &str) -> Option<PathBuf> {
    // URL parsers can repair malformed paths or turn backslashes into
    // separators. Require an explicit local authority and valid escapes.
    let (scheme, rest) = raw.split_once("://")?;
    let (authority, pathname) = rest.split_once('/')?;
    if raw.trim() != raw
        || !scheme.eq_ignore_ascii_case("file")
        || pathname.starts_with('/')
        || pathname.split('/').enumerate().any(|(index, part)| {
            // The URL parser rewrites a leading drive alias and removes
            // even percent-encoded dot components before to_file_path().
            (index == 0 && matches!(part.as_bytes(), [drive, b'|'] if drive.is_ascii_alphabetic()))
                || [".", "..", "%2e", ".%2e", "%2e.", "%2e%2e"]
                    .iter()
                    .any(|dot| part.eq_ignore_ascii_case(dot))
        })
        || !(authority.is_empty() || authority.eq_ignore_ascii_case("localhost"))
        || raw.contains('\\')
        || raw.chars().any(char::is_control)
        || raw.split('%').skip(1).any(|tail| {
            tail.get(..2).is_none_or(|hex| {
                !hex.bytes().all(|byte| byte.is_ascii_hexdigit())
                    || matches!(u8::from_str_radix(hex, 16), Err(_) | Ok(0 | b'/' | b'\\'))
            })
        })
    {
        return None;
    }
    #[cfg(windows)]
    if !matches!(pathname.as_bytes(), [drive, b':', b'/', ..] if drive.is_ascii_alphabetic()) {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    if url.host_str().is_some() || url.query().is_some() || url.fragment().is_some() {
        return None;
    }
    let path = url.to_file_path().ok()?;
    (path.is_absolute() && is_local(&path)).then_some(path)
}

pub(crate) fn is_local(path: &Path) -> bool {
    let Some(raw) = path.to_str() else {
        return false;
    };
    if raw.is_empty() || raw.contains('\0') || raw.contains("://") || raw.starts_with("//") {
        return false;
    }
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        path.components().all(|part| match part {
            Component::Prefix(prefix) => {
                path.is_absolute()
                    && matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
            }
            Component::RootDir => path.is_absolute(),
            Component::Normal(name) => name.to_str().is_some_and(windows_file_name),
            _ => true,
        })
    }
    #[cfg(not(windows))]
    !raw.starts_with(r"\\")
}

// Win32 may trim names, open a named stream or map a device alias before
// canonicalization. Verbatim disk paths from canonicalize still need checking.
#[cfg(any(test, windows))]
fn windows_file_name(name: &str) -> bool {
    if name.ends_with([' ', '.']) || name.contains(':') {
        return false;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ');
    if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"]
        .iter()
        .any(|device| stem.eq_ignore_ascii_case(device))
    {
        return false;
    }
    !stem.split_at_checked(3).is_some_and(|(port, n)| {
        (port.eq_ignore_ascii_case("COM") || port.eq_ignore_ascii_case("LPT"))
            && matches!(
                n,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
    })
}

pub(crate) fn resolve(path: &Path) -> Option<PathBuf> {
    // A trailing separator or "/." makes lstat follow the directory link.
    // Inspect the leaf without those suffixes, then resolve the original path.
    if !is_local(path)
        || is_symlink_or_reparse(&path.components().as_path().symlink_metadata().ok()?)
    {
        return None;
    }
    let path = path.canonicalize().ok()?;
    is_local(&path).then_some(path)
}

fn readable(path: &Path) -> bool {
    let Ok(Some(mut file)) = open_regular_file(path) else {
        return false;
    };
    if !file_intent(path).can_play() {
        return true;
    }
    let mut header = [0; 512];
    file.read(&mut header)
        .is_ok_and(|n| plausible_media(&header[..n]))
}

// Keep obvious archives, documents and external playlists out of the
// player even under a media suffix. This is not a decoder.
fn plausible_media(header: &[u8]) -> bool {
    let bytes = header.trim_ascii_start();
    let bytes = bytes
        .strip_prefix(b"\xef\xbb\xbf")
        .unwrap_or(bytes)
        .trim_ascii_start();
    !bytes.is_empty()
        && ![
            b"PK\x03\x04".as_slice(),
            b"PK\x05\x06",
            b"%PDF-",
            b"#EXTM3U",
            b"#EXTINF:",
            b"# mpv EDL",
            b"http://",
            b"https://",
            b"file://",
            b"[playlist]",
            b"WEBVTT",
            b"<?xml",
        ]
        .iter()
        .any(|prefix| {
            bytes
                .get(..prefix.len())
                .is_some_and(|s| s.eq_ignore_ascii_case(prefix))
        })
}

pub fn recheck_media(path: &Path) -> bool {
    file_intent(path).can_play() && resolve(path).as_deref() == Some(path) && readable(path)
}

fn list_directory(path: PathBuf, inputs: &mut Vec<LocalInput>, remaining: &mut usize) {
    // Only list direct regular children. Open file contents on selection.
    let Ok(mut entries) = fs::read_dir(&path) else {
        inputs.push(LocalInput::Unreadable);
        return;
    };
    let mut files = Vec::new();
    let mut incomplete = false;
    for result in entries.by_ref().take(*remaining) {
        *remaining -= 1;
        match result.and_then(|entry| Ok((entry.metadata()?, entry.path()))) {
            Ok((meta, path)) if meta.is_file() && !is_symlink_or_reparse(&meta) => {
                if is_local(&path) {
                    files.push(path);
                } else {
                    incomplete = true;
                }
            }
            Err(_) => incomplete = true,
            _ => {}
        }
    }
    files.sort();
    inputs.push(LocalInput::Directory {
        path,
        truncated: incomplete || entries.next().is_some(),
    });
    inputs.extend(files.into_iter().map(LocalInput::Listed));
}

/// Keep the empty and single-media startup probe stable. In a mixed batch,
/// report only ordinal and intent, never paths, URLs or file contents.
pub fn check_inputs(batch: &LocalBatch, mode: super::Mode) -> Result<&'static str, &'static str> {
    let mut player = Player::default();
    let status = if let Some(path) = batch.playback() {
        let _request = player.open(path.to_owned()).ok_or("player closed")?;
        "local input prepared"
    } else {
        "idle"
    };
    player.close();
    if !batch.items().is_empty()
        && batch.items().iter().all(|item| {
            matches!(
                item.intent(),
                OpenIntent::Unreadable | OpenIntent::Directory { .. }
            )
        })
    {
        return Err("expected a readable local file");
    }
    if mode.reports_selection() && (batch.items().len() > 1 || batch.playback().is_none()) {
        let attachment = Selection::sidecar(batch)
            .and_then(|candidate| candidate.read_for(batch.playback()?))
            .is_some();
        for (index, item) in batch.items().iter().enumerate() {
            let outcome = match item.intent() {
                OpenIntent::Play => "play",
                OpenIntent::Media => "media retained",
                OpenIntent::Subtitle { media: Some(row) }
                    if Some(row) == batch.start_row() && !attachment =>
                {
                    "subtitle (not attached)"
                }
                OpenIntent::Subtitle { media: Some(row) } => {
                    println!("#{} subtitle for #{}", index + 1, row + 1);
                    continue;
                }
                OpenIntent::Subtitle { media: None } => "subtitle",
                OpenIntent::Image => "image",
                OpenIntent::Document => "document",
                OpenIntent::Package => "package (not installed)",
                OpenIntent::Directory { truncated: false } => "directory",
                OpenIntent::Directory { truncated: true } => "directory (partial)",
                OpenIntent::Unknown => "unknown",
                OpenIntent::Unreadable => "unreadable",
            };
            println!("#{} {outcome}", index + 1);
        }
    }
    Ok(status)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn association_requires_unambiguous_local_file_urls() {
        for url in [
            "https://localhost/music.mp3",
            "file://host/video.mp4",
            "file:clip.mp4",
            "file:////server/mount/clip.mp4",
            "file://user@localhost/clip.mp4",
            "file:///video.mp4#next",
            "file:///clip.mp4?key=1",
            "file:///bad%xx",
            "file:///bad%+3",
            "file:///other.mp4 ",
            "file:///bad%00",
            "file:///%2Fserver/next",
            "file:///%5C%5Cserver/share",
            "file:///folder/../clip.mp4",
            "file:///folder/%2E./clip.mp4",
            "file:///folder/%2e%2E/clip.mp4",
            "file:///folder/.%2E/clip.mp4",
            "file:///folder/%2E/clip.mp4",
            "file:///C|/clip.mp4",
        ] {
            assert!(file_url(url).is_none(), "{url}");
        }
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("猫 #1%.WAV");
        fs::write(&file, b"sample").unwrap();
        let url = Url::from_file_path(&file).unwrap().to_string();
        assert_eq!(
            file_url(&url.replacen("file://", "FILE://LOCALHOST", 1)),
            Some(file.clone())
        );
        #[cfg(unix)]
        assert_eq!(
            file_url("file:///films/take%2E%2E2%7Cdraft.mp4"),
            Some(PathBuf::from("/films/take..2|draft.mp4"))
        );
        let batch = Selection::Urls(vec!["file://host/secret".into(), url]).prepare();
        assert_eq!(batch.items()[0].intent(), OpenIntent::Unreadable);
        assert_eq!(
            batch.playback(),
            Some(file.canonicalize().unwrap().as_path())
        );
    }

    #[test]
    fn windows_file_names_cannot_be_reinterpreted_as_devices_or_streams() {
        for name in ["NUL.wav", "com¹.mkv", "Lpt9", "AUX .png", "x:y", "x.", "x "] {
            assert!(!windows_file_name(name), "{name}");
        }
        for name in [
            "COM10.mp4",
            "source.png",
            "辅助.mov",
            "猫.mkv",
            "auxiliary.jpg",
        ] {
            assert!(windows_file_name(name), "{name}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn local_disk_paths_exclude_device_aliases_and_alternate_streams() {
        for raw in [
            r"\\server\share\clip.mp4",
            r"\\?\UNC\server\share\clip.mp4",
            r"\\.\PhysicalDrive0",
            r"C:relative.mp4",
            r"C:\AUX\clip.mp4",
            r"C:\movies\COM¹.mp4",
            r"C:\movies\NUL .mp4",
            r"C:\movies\clip.mp4:stream.mp4",
            r"C:\movies.\clip.mp4",
            r"C:\movies\clip.mp4 ",
        ] {
            assert!(!is_local(Path::new(raw)), "{raw}");
        }
        for raw in [
            r"C:\movies\auxiliary.mp4",
            r"\\?\D:\movies\COM10.mp4",
            r"relative\猫.mp4",
        ] {
            assert!(is_local(Path::new(raw)), "{raw}");
        }
        for url in [
            "file:///C:/folder/NUL.mp4",
            "file:///C:/folder/clip.mp4%3Astream.mp4",
            "file:///C:/folder/clip.mp4%20",
            "file:///C:",
        ] {
            assert!(file_url(url).is_none(), "{url}");
        }
    }

    #[test]
    fn disguised_inputs_and_changed_files_do_not_reach_playback() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("video.mp4");
        fs::write(&file, b"sample").unwrap();
        let path = file.canonicalize().unwrap();
        assert!(recheck_media(&path));
        for bytes in [
            b"PK\x03\x04...".as_slice(),
            b"  %PDF-1.6",
            b"\xef\xbb\xbf#EXTM3U\nhttps://host/",
            b"",
            b" \r\n\xef\xbb\xbf[PlAyLiSt]\nFile1=https://host/",
            b"\t\r\n ",
            b"https://host/stream\n",
            b"\xef\xbb\xbf# mpv EDL v0\n",
        ] {
            fs::write(&file, bytes).unwrap();
            assert!(!recheck_media(&path));
            assert!(
                Selection::Paths(vec![file.clone()])
                    .prepare()
                    .playback()
                    .is_none()
            );
        }
        fs::remove_file(file).unwrap();
        assert!(!recheck_media(&path));
    }

    #[test]
    fn still_images_are_rechecked_before_opening_a_directory_entry() {
        let root = tempfile::tempdir().unwrap();
        let picture = root.path().join("preview.PNG");
        fs::write(&picture, b"\x89PNG\r\n\x1a\n").unwrap();
        let batch = Selection::Paths(vec![root.path().to_owned()]).prepare();
        assert!(batch.playback().is_none());
        let path = batch.items()[1].path().unwrap();
        assert!(recheck_media(path));
        fs::write(&picture, b" %PDF-1.7").unwrap();
        assert!(!recheck_media(path));
        let direct = Selection::Paths(vec![picture]).prepare();
        assert_eq!(direct.items()[0].intent(), OpenIntent::Unreadable);
    }

    #[cfg(unix)]
    #[test]
    fn links_with_a_trailing_separator_cannot_expand_another_directory() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("folder");
        let link = root.path().join("link");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("private.mp4"), b"sample").unwrap();
        std::os::unix::fs::symlink(folder, &link).unwrap();
        for candidate in [link.clone(), link.join(""), link.join(".")] {
            let batch = Selection::Paths(vec![candidate]).prepare();
            assert_eq!(batch.items().len(), 1);
            assert_eq!(batch.items()[0].intent(), OpenIntent::Unreadable);
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_unrepresentable_path_never_opens_a_lossy_substitute() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

        let root = tempfile::tempdir().unwrap();
        let opaque = root.path().join(OsStr::from_bytes(b"\xff.wav"));
        let other = root.path().join("�.wav");
        // APFS rejects non-UTF-8 names before they can be enumerated. Still
        // pass the exact invalid bytes to the application on every Unix.
        assert!(!is_local(&opaque));
        #[cfg(not(target_os = "macos"))]
        fs::write(&opaque, b"first").unwrap();
        fs::write(&other, b"second").unwrap();
        let batch = Selection::Paths(vec![opaque, root.path().to_owned()]).prepare();
        assert_eq!(batch.items().len(), 3);
        assert_eq!(batch.items()[0].intent(), OpenIntent::Unreadable);
        assert_eq!(
            batch.items()[1].intent(),
            OpenIntent::Directory {
                truncated: !cfg!(target_os = "macos")
            }
        );
        assert_eq!(
            batch.items()[2].path(),
            Some(other.canonicalize().unwrap().as_path())
        );
        assert!(batch.playback().is_none());
    }

    #[test]
    fn directory_listing_is_shallow_ordered_and_never_autoplays() {
        let root = tempfile::tempdir().unwrap();
        let child = root.path().join("nested");
        fs::create_dir(&child).unwrap();
        fs::write(child.join("hidden.mp4"), b"sample").unwrap();
        fs::write(root.path().join("z.mkv"), b"sample").unwrap();
        fs::write(root.path().join("a.pdf"), b"sample").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(child.join("hidden.mp4"), root.path().join("symlink.mp4"))
            .unwrap();
        let batch = Selection::Paths(vec![root.path().to_owned()]).prepare();
        assert_eq!(batch.items().len(), 3);
        assert_eq!(batch.items()[1].intent(), OpenIntent::Document);
        assert_eq!(batch.items()[2].intent(), OpenIntent::Media);
        assert!(batch.playback().is_none());
    }

    #[test]
    fn a_partial_listing_does_not_swallow_a_later_explicit_input() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("set");
        fs::create_dir(&folder).unwrap();
        for index in 0..257 {
            fs::write(folder.join(format!("take{index}.mkv")), b"sample").unwrap();
        }
        let audio = root.path().join("voice.mp3");
        fs::write(&audio, b"sample").unwrap();
        let batch = Selection::Paths(vec![folder, audio.clone()]).prepare();
        assert_eq!(batch.items().len(), 258);
        assert_eq!(
            batch.items()[0].intent(),
            OpenIntent::Directory { truncated: true }
        );
        assert_eq!(
            batch.playback(),
            Some(audio.canonicalize().unwrap().as_path())
        );
    }

    #[test]
    fn a_selection_shares_one_listing_budget_and_keeps_explicit_items() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("set");
        fs::create_dir(&folder).unwrap();
        for index in 0..256 {
            fs::write(folder.join(format!("take{index}.mkv")), b"sample").unwrap();
        }
        let audio = root.path().join("voice.mp3");
        fs::write(&audio, b"sample").unwrap();
        let batch = Selection::Paths(vec![folder.clone(), folder, audio.clone()]).prepare();
        assert_eq!(batch.items().len(), 259);
        assert_eq!(
            batch.items()[0].intent(),
            OpenIntent::Directory { truncated: false }
        );
        assert_eq!(
            batch.items()[257].intent(),
            OpenIntent::Directory { truncated: true }
        );
        assert_eq!(
            batch.playback(),
            Some(audio.canonicalize().unwrap().as_path())
        );
    }
}
