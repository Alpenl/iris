//! Explicit two-row approval on one immutable listing, before either GET.
use super::{Failure, Job, ReadError, ReadPurpose, ReadSource, Session, SplitTracks};
use crate::ui::sources::{Action, PAGE, Target};
use iris_app::resources::{hls::MAX_VOD_BYTES, strong_http_revision};
use std::rc::Rc;

pub(in crate::ui::sources) struct Split {
    listing: (u64, u64),
    video: usize,
    options: Vec<usize>,
    pub(in crate::ui::sources) audio: Option<usize>,
    pub(in crate::ui::sources) offset: usize,
}

fn track(session: &Session, row: usize, audio: bool) -> Option<(&str, u64)> {
    let Target::File {
        url,
        size: Some(size),
        etag: Some(tag),
    } = &session.rows().get(row)?.target
    else {
        return None;
    };
    if !session.confirmed_local()
        || !strong_http_revision(tag)
        || !(1..MAX_VOD_BYTES as u64).contains(size)
    {
        return None;
    }
    let leaf = url.as_str().strip_prefix(session.folder().url().as_str())?;
    Some((SplitTracks::digest(leaf, audio)?, *size))
}

impl Split {
    pub(in crate::ui::sources) fn has_offer(session: &Session, video: usize) -> bool {
        track(session, video, false).is_some_and(|(_, bytes)| {
            session
                .index
                .min_audio_split_bytes
                .is_some_and(|min_audio| min_audio + bytes <= MAX_VOD_BYTES as u64)
        })
    }

    pub(in crate::ui::sources) fn offer(session: &Session, video: usize) -> Option<Self> {
        let (_, bytes) = track(session, video, false)?;
        let options: Vec<_> = session
            .index
            .audio_splits
            .iter()
            .filter_map(|&(i, size)| (size + bytes <= MAX_VOD_BYTES as u64).then_some(i))
            .collect();
        (!options.is_empty()).then(|| Self {
            listing: session.listing_id(),
            video,
            options,
            audio: None,
            offset: 0,
        })
    }

    /// The first track shown, how many are, and how many there are.
    pub(in crate::ui::sources) fn position(&self) -> (usize, usize, usize) {
        let all = self.options.len();
        (self.offset, all.saturating_sub(self.offset).min(PAGE), all)
    }

    pub(in crate::ui::sources) fn controls(&self, mut add: impl FnMut(Action)) {
        add(Action::Back);
        if self.audio.is_some() {
            add(Action::ApproveSplit);
            return;
        }
        for &i in self.options.iter().skip(self.offset).take(PAGE) {
            add(Action::Audio(i));
        }
        if self.offset > 0 {
            add(Action::Previous);
        }
        if self.offset + PAGE < self.options.len() {
            add(Action::Next);
        }
    }

    pub(super) fn approve(
        self,
        session: &mut Session,
        video: usize,
    ) -> Result<(Rc<ReadSource>, Job), Failure> {
        let audio = self
            .audio
            .filter(|i| self.options.contains(i))
            .ok_or(Failure::Split)?;
        if self.listing != session.listing_id() || self.video != video {
            return Err(ReadError::Changed.into());
        }
        let vd = track(session, video, false)
            .ok_or(Failure::Split)?
            .0
            .to_owned();
        let ad = track(session, audio, true)
            .ok_or(Failure::Split)?
            .0
            .to_owned();
        let v = session.open(video).map_err(|_| Failure::Split)?;
        let a = session.open(audio).map_err(|_| Failure::Split)?;
        let tracks = SplitTracks::approve(
            v.source.grant(ReadPurpose::Open, 0..v.size, v.expires)?,
            a.source.grant(ReadPurpose::Open, 0..a.size, a.expires)?,
        )?;
        Ok((Rc::new(v.source), Job::Split(Box::new(tracks), vd, ad)))
    }
}
