//! Names of the tracks inside a media file. They come from the file, so only
//! plain, single-line words reach the interface, and never a log.
use iris_base::text::is_control_or_bidi;
use std::{fmt, sync::Arc};

#[derive(Clone, PartialEq, Eq)]
pub struct TrackName {
    /// The player's own number for the track, unique within its kind.
    pub id: u32,
    /// Lowercase language tag, such as `en`, `jpn` or `zh-hans`.
    pub language: Option<Arc<str>>,
    pub title: Option<Arc<str>>,
}

impl TrackName {
    pub(crate) fn new(track: &iris_mpv::Track) -> Self {
        let plain = |text: &str| {
            let text = text.trim();
            (!text.is_empty() && !text.chars().any(is_control_or_bidi)).then(|| text.to_owned())
        };
        Self {
            id: track.id,
            language: plain(&track.language)
                .map(|tag| tag.to_ascii_lowercase())
                .filter(|tag| !matches!(tag.as_str(), "und" | "mis" | "zxx"))
                .map(Into::into),
            title: plain(&track.title).map(Into::into),
        }
    }
}

impl fmt::Debug for TrackName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TrackName")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_words_become_a_name() {
        let name = |language: &str, title: &str| {
            let name = TrackName::new(&iris_mpv::Track {
                kind: iris_mpv::TrackKind::Audio,
                id: 1,
                language: language.into(),
                title: title.into(),
            });
            (
                name.language.as_deref().map(str::to_owned),
                name.title.as_deref().map(str::to_owned),
            )
        };
        assert_eq!(
            name("zh-Hans", " 导演评论 "),
            (Some("zh-hans".into()), Some("导演评论".into()))
        );
        assert_eq!(name("und", ""), (None, None));
        assert_eq!(name("a\nb", "x\u{202e}y"), (None, None));
    }
}
