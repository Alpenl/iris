//! Order and resource handles are local to one opening gesture. No engine,
//! viewer or installer is invoked to discover the intent of another item.
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};

/// Files granted directly may start playback. Browsing a directory must
/// leave the playing session alone until a particular row is chosen.
pub enum LocalInput {
    File(PathBuf),
    Listed(PathBuf),
    Directory { path: PathBuf, truncated: bool },
    Unreadable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OpenIntent {
    Play,
    Media,
    Image,
    /// Zero-based row of a unique same-directory, same-stem media item.
    Subtitle {
        media: Option<usize>,
    },
    Document,
    Package,
    Directory {
        truncated: bool,
    },
    Unknown,
    Unreadable,
}

impl OpenIntent {
    pub fn can_play(self) -> bool {
        matches!(self, Self::Play | Self::Media | Self::Image)
    }
}

pub struct LocalItem {
    path: Option<PathBuf>,
    intent: OpenIntent,
    pub(super) listed: bool,
}

impl LocalItem {
    pub fn intent(&self) -> OpenIntent {
        self.intent
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }
}

#[derive(Default)]
pub struct LocalBatch {
    // Selecting another row preserves this identity. Re-dropping the same
    // files creates a new grant even when all paths and row numbers match.
    pub(super) gesture: Arc<()>,
    items: Vec<LocalItem>,
    playing: Option<(usize, OpenIntent)>,
}

impl LocalBatch {
    pub fn route(inputs: impl IntoIterator<Item = LocalInput>) -> Self {
        let iter = inputs.into_iter();
        let mut batch = Self {
            items: Vec::with_capacity(iter.size_hint().0),
            ..Self::default()
        };
        let mut has_subtitles = false;
        for input in iter {
            let row = batch.items.len();
            let listed = matches!(input, LocalInput::Listed(_));
            let (path, intent) = match input {
                LocalInput::Unreadable => (None, OpenIntent::Unreadable),
                LocalInput::Directory { path, truncated } => {
                    (Some(path), OpenIntent::Directory { truncated })
                }
                LocalInput::File(path) | LocalInput::Listed(path) => {
                    let mut intent = file_intent(&path);
                    has_subtitles |= matches!(intent, OpenIntent::Subtitle { .. });
                    if !listed && batch.playing.is_none() && intent.can_play() {
                        batch.playing = Some((row, intent));
                        intent = OpenIntent::Play;
                    }
                    (Some(path), intent)
                }
            };
            batch.items.push(LocalItem {
                path,
                intent,
                listed,
            });
        }

        if has_subtitles {
            // A subtitle can precede its target. Never guess across directories
            // or when the same stem names two different rows.
            let key = |p: &Path| {
                (
                    p.parent().map(Path::to_path_buf),
                    p.file_stem().map(std::ffi::OsStr::to_os_string),
                )
            };
            let mut matches = HashMap::new();
            for (row, item) in batch.items.iter().enumerate() {
                if (item.intent == OpenIntent::Media
                    || batch.playing == Some((row, OpenIntent::Media)))
                    && let Some(path) = item.path.as_deref()
                {
                    matches
                        .entry(key(path))
                        .and_modify(|target| *target = None)
                        .or_insert(Some(row));
                }
            }
            for item in &mut batch.items {
                if let (Some(path), OpenIntent::Subtitle { media }) = (&item.path, &mut item.intent)
                {
                    *media = matches.get(&key(path)).copied().flatten();
                }
            }
        }
        batch
    }

    pub fn items(&self) -> &[LocalItem] {
        &self.items
    }
    pub fn start_row(&self) -> Option<usize> {
        self.playing.map(|(row, _)| row)
    }
    pub fn playback(&self) -> Option<&Path> {
        self.items.get(self.start_row()?)?.path()
    }
    pub fn select_media(&mut self, row: usize) -> Option<&Path> {
        let kind = self.items.get(row)?.intent;
        if !matches!(kind, OpenIntent::Media | OpenIntent::Image) {
            return None;
        }
        if let Some((old, original)) = self.playing.replace((row, kind)) {
            self.items[old].intent = original;
        }
        self.items[row].intent = OpenIntent::Play;
        self.playback()
    }
}

fn is_video_ext(ext: &str) -> bool {
    matches!(
        ext,
        "mp4"
            | "m4v"
            | "mov"
            | "mkv"
            | "webm"
            | "avi"
            | "flv"
            | "wmv"
            | "asf"
            | "ogv"
            | "3gp"
            | "3g2"
            | "mts"
            | "m2ts"
            | "ts"
            | "mpg"
            | "mpeg"
            | "vob"
            | "m2v"
            | "y4m"
            | "rm"
            | "rmvb"
            | "mxf"
    )
}

fn lower_ext<'a>(path: &Path, buf: &'a mut [u8; 10]) -> Option<&'a str> {
    let bytes = path.extension()?.to_str()?.as_bytes();
    if bytes.len() > buf.len() || !bytes.is_ascii() {
        return None;
    }
    buf[..bytes.len()].copy_from_slice(bytes);
    buf[..bytes.len()].make_ascii_lowercase();
    std::str::from_utf8(&buf[..bytes.len()]).ok()
}

/// A name that promises moving pictures. Playback still decides by content.
pub fn is_video(path: &Path) -> bool {
    let mut buf = [0u8; 10];
    lower_ext(path, &mut buf).is_some_and(is_video_ext)
}

pub fn file_intent(path: &Path) -> OpenIntent {
    let mut buf = [0u8; 10];
    let Some(ext) = lower_ext(path, &mut buf) else {
        return OpenIntent::Unknown;
    };
    match ext {
        ext if is_video_ext(ext) => OpenIntent::Media,
        "mp3" | "m4a" | "m4b" | "aac" | "alac" | "flac" | "opus" | "ogg" | "oga" | "wav"
        | "aif" | "aiff" | "wma" | "ac3" | "eac3" | "dts" | "ape" | "wv" | "mka" => {
            OpenIntent::Media
        }
        "jpg" | "jpeg" | "jpe" | "jfif" | "png" | "apng" | "gif" | "tiff" | "tif" | "bmp"
        | "webp" | "avif" | "heic" | "heif" | "jxl" | "dng" | "cr2" | "nef" | "arw" => {
            OpenIntent::Image
        }
        "srt" | "ass" | "ssa" | "vtt" | "sub" | "idx" | "sup" | "lrc" => {
            OpenIntent::Subtitle { media: None }
        }
        "pdf" | "pptx" | "ppt" | "epub" | "doc" | "docx" | "txt" | "md" => OpenIntent::Document,
        "irisplugin" => OpenIntent::Package,
        _ => OpenIntent::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_files_cannot_replace_or_become_playback() {
        let mut batch = LocalBatch::route([
            LocalInput::File("deck.PDF".into()),
            LocalInput::File("clip.Y4M".into()),
            LocalInput::File("song.FlAc".into()),
            LocalInput::File("clip.mp4.IrisPlugin".into()),
            LocalInput::File("photo.png".into()),
            LocalInput::File("stream.m3u8".into()),
            LocalInput::File("no_extension".into()),
            LocalInput::Unreadable,
        ]);
        assert_eq!(batch.playback(), Some(Path::new("clip.Y4M")));
        for row in [0, 3, 5, 6, 7, 8] {
            assert!(batch.select_media(row).is_none());
        }
        assert_eq!(batch.playback(), Some(Path::new("clip.Y4M")));
        assert_eq!(batch.select_media(2), Some(Path::new("song.FlAc")));
        assert_eq!(batch.items()[1].intent(), OpenIntent::Media);
        assert_eq!(batch.items()[2].intent(), OpenIntent::Play);
        assert_eq!(batch.select_media(4), Some(Path::new("photo.png")));
        assert_eq!(batch.items()[2].intent(), OpenIntent::Media);
    }

    #[test]
    fn subtitle_association_requires_a_unique_sibling_even_in_a_reordered_batch() {
        let batch = LocalBatch::route(
            [
                "a/1.srt", "b/1.wav", "a/1.mkv", "c/1.ass", "a/2.mp4", "a/2.mov", "a/2.srt",
            ]
            .map(|path| LocalInput::File(path.into())),
        );
        assert_eq!(
            batch.items()[0].intent(),
            OpenIntent::Subtitle { media: Some(2) }
        );
        for row in [3, 6] {
            assert_eq!(
                batch.items()[row].intent(),
                OpenIntent::Subtitle { media: None }
            );
        }
        assert_eq!(batch.playback(), Some(Path::new("b/1.wav")));
    }

    #[test]
    fn jpeg_aliases_are_playable_but_only_audio_can_claim_their_subtitle() {
        let mut batch = LocalBatch::route([
            LocalInput::File("set/take.JpE".into()),
            LocalInput::File("set/take.jFiF".into()),
            LocalInput::File("set/take.srt".into()),
            LocalInput::File("set/take.ALAC".into()),
        ]);
        assert_eq!(batch.start_row(), Some(0));
        assert_eq!(batch.items()[1].intent(), OpenIntent::Image);
        assert_eq!(
            batch.items()[2].intent(),
            OpenIntent::Subtitle { media: Some(3) }
        );
        assert_eq!(batch.items()[3].intent(), OpenIntent::Media);
        assert_eq!(batch.select_media(3), Some(Path::new("set/take.ALAC")));
        assert_eq!(batch.items()[0].intent(), OpenIntent::Image);
        assert_eq!(batch.select_media(1), Some(Path::new("set/take.jFiF")));
    }

    #[test]
    fn browsing_is_distinct_from_opening_and_a_duplicate_keeps_its_row() {
        let mut batch = LocalBatch::route([
            LocalInput::Listed("set/take.mp4".into()),
            LocalInput::Listed("set/take.mp4".into()),
            LocalInput::Listed("set/take.srt".into()),
        ]);
        assert!(batch.playback().is_none());
        assert_eq!(
            batch.items()[2].intent(),
            OpenIntent::Subtitle { media: None }
        );
        assert_eq!(batch.select_media(1), Some(Path::new("set/take.mp4")));
        assert_eq!(batch.items()[0].intent(), OpenIntent::Media);
    }
}
