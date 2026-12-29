//! Prepare only an unambiguous companion already granted by this opening
//! gesture. Never scan the parent, and never give a path to the decoder.
use super::{Selection, is_local, resolve};
use iris_app::{LocalBatch, OpenIntent, file_intent};
use iris_base::fs_util::{FileStamp, read_stamped_file_bounded};
use iris_media::SubtitleTrack;
use std::path::{Path, PathBuf};

pub(crate) struct Sidecar {
    media: PathBuf,
    track: PathBuf,
}

impl Selection {
    /// No I/O here. Snapshot the selected row before starting its file check.
    pub(crate) fn sidecar(batch: &LocalBatch) -> Option<Sidecar> {
        let selected = batch.start_row()?;
        let media = batch.playback()?;
        if !media.is_absolute() || !is_local(media) || file_intent(media) != OpenIntent::Media {
            return None;
        }
        if batch.items().iter().any(|item| {
            item.intent() == OpenIntent::Directory { truncated: true }
                && item.path() == media.parent()
        }) {
            return None;
        }
        // The application already requires a unique same-stem media
        // sibling. Also require uniqueness in the other direction.
        let mut tracks = batch.items().iter().filter(|item| {
            item.intent()
                == OpenIntent::Subtitle {
                    media: Some(selected),
                }
        });
        let track = tracks.next()?.path()?;
        if tracks.next().is_some() || !track.is_absolute() || !is_local(track) {
            return None;
        }
        SubtitleTrack::source_limit(track.extension()?.to_str()?)?;
        Some(Sidecar {
            media: media.to_owned(),
            track: track.to_owned(),
        })
    }

    /// A direct gesture explicitly chooses a subtitle. Its name need not
    /// match the movie, but no additional file may be followed or opened.
    pub(crate) fn subtitle_file(path: &Path) -> Option<SubtitleTrack> {
        if !path.is_absolute() {
            return None;
        }
        let track = resolve(path)?;
        read_track(&track, None)
    }
}

impl Sidecar {
    /// Failure drops only this optional attachment. The caller checks the
    /// load generation again after the background task finishes.
    pub(crate) fn read_for(self, current: &Path) -> Option<SubtitleTrack> {
        if current != self.media
            || resolve(current)? != self.media
            || resolve(&self.track)? != self.track
        {
            return None;
        }
        let media = FileStamp::read(current).ok()??;
        let track = read_track(&self.track, Some(&media))?;
        FileStamp::verify(current, Some(&media)).ok()?;
        Some(track)
    }
}

fn read_track(path: &Path, media: Option<&FileStamp>) -> Option<SubtitleTrack> {
    let kind = path.extension()?.to_str()?;
    let limit = SubtitleTrack::source_limit(kind)?;
    let (bytes, stamp) = read_stamped_file_bounded(path, limit).ok()??;
    if media == Some(&stamp) || bytes.len() as u64 != stamp.len() {
        return None;
    }
    let track = SubtitleTrack::parse(kind, std::str::from_utf8(&bytes).ok()?)?;
    FileStamp::verify(path, Some(&stamp)).ok()?;
    Some(track)
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_app::LocalInput;
    use iris_media::MAX_SUBTITLE_BYTES;
    use std::fs;

    const SRT: &str = "1\r\n00:00:00,000 --> 00:00:03,000\r\n你好\r\n";

    #[test]
    fn only_a_unique_same_gesture_pair_may_attach() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let batch = |paths: &[&str]| {
            LocalBatch::route(paths.iter().map(|name| LocalInput::File(root.join(name))))
        };
        let mut selected = batch(&["a/take.SRT", "a/take.jpg", "a/take.wav"]);
        assert!(Selection::sidecar(&selected).is_none());
        selected.select_media(2).unwrap();
        assert!(Selection::sidecar(&selected).is_some());
        for paths in [
            &["a/take.mp4", "b/take.srt"][..],
            &["a/take.mp4", "a/else.srt"],
            &["a/take.mp4", "a/take.flac", "a/take.srt"],
            &["a/take.mp4", "a/take.mp4", "a/take.srt"],
            &["a/take.mp4", "a/take.srt", "a/take.srt"],
            &["a/take.mp4", "a/take.ass", "a/take.srt"],
            &["a/take.mp4", "a/take.idx"],
            &["a/take.mp4", "a/take.sup"],
        ] {
            let selection = batch(paths);
            assert!(Selection::sidecar(&selection).is_none(), "{paths:?}");
            assert_eq!(
                selection.playback(),
                Some(root.join("a/take.mp4").as_path())
            );
        }
        for prefix in ["https://remote.invalid", "//remote.invalid/share"] {
            let remote = LocalBatch::route(
                ["mp4", "srt"]
                    .map(|ext| LocalInput::File(PathBuf::from(format!("{prefix}/take.{ext}")))),
            );
            assert!(Selection::sidecar(&remote).is_none());
        }
        let mut partial = LocalBatch::route([
            LocalInput::Directory {
                path: root.clone(),
                truncated: true,
            },
            LocalInput::Listed(root.join("take.mp4")),
            LocalInput::Listed(root.join("take.srt")),
        ]);
        partial.select_media(1).unwrap();
        assert!(Selection::sidecar(&partial).is_none());
    }

    #[test]
    fn a_stale_target_or_an_invalid_attachment_never_stops_the_movie() {
        let dir = tempfile::tempdir().unwrap();
        let track = dir.path().join("片 #1.SRT");
        let movie = dir.path().join("片 #1.mp4");
        fs::write(&movie, b"synthetic").unwrap();
        fs::write(&track, format!("\u{feff}{SRT}")).unwrap();
        let alone = Selection::Paths(vec![movie.clone()]).prepare();
        assert!(Selection::sidecar(&alone).is_none());
        let batch = Selection::Paths(vec![track.clone(), movie]).prepare();
        let current = batch.playback().unwrap();
        let candidate = || Selection::sidecar(&batch).unwrap();
        assert!(
            candidate()
                .read_for(&current.with_extension("wav"))
                .is_none()
        );
        assert!(candidate().read_for(current).is_some());
        fs::write(&track, b"#EXTM3U\nhttps://remote.invalid/").unwrap();
        assert!(candidate().read_for(current).is_none());
        fs::File::create(&track)
            .unwrap()
            .set_len(MAX_SUBTITLE_BYTES as u64 + 1)
            .unwrap();
        assert!(candidate().read_for(current).is_none());
        #[cfg(unix)]
        {
            let other = dir.path().join("other.srt");
            fs::write(&other, SRT).unwrap();
            fs::remove_file(&track).unwrap();
            std::os::unix::fs::symlink(other, &track).unwrap();
            assert!(candidate().read_for(current).is_none());
        }
        assert!(super::super::recheck_media(current));
    }

    #[test]
    fn explicit_text_may_use_a_different_name_but_no_auxiliary_files() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("译文.SrT");
        let words = folder.path().join("local.txt");
        fs::write(&words, "plain").unwrap();
        assert!(Selection::subtitle_file(&words).is_some());
        let media = folder.path().join("local.wav");
        fs::write(&media, b"fixture").unwrap();
        let batch = Selection::Paths(vec![words.clone(), media]).prepare();
        assert!(Selection::sidecar(&batch).is_none());
        fs::write(&words, "HTTPS://invalid/").unwrap();
        assert!(Selection::subtitle_file(&words).is_none());
        fs::write(&path, SRT).unwrap();
        assert!(Selection::subtitle_file(&path).is_some());
        fs::write(&path, b"\xff\xfe\x00invalid").unwrap();
        assert!(Selection::subtitle_file(&path).is_none());
        let pair = folder.path().join("translation.idx");
        fs::write(&pair, SRT).unwrap();
        assert!(Selection::subtitle_file(&pair).is_none());
        assert!(Selection::subtitle_file(Path::new("https://remote.invalid/a.srt")).is_none());
        assert!(Selection::subtitle_file(Path::new("//remote.invalid/share/a.srt")).is_none());
    }
}
