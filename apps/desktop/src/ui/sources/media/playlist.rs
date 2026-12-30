//! The manifest can propose names, never authorize a URL. Resolve every name
//! against this already listed WebDAV page, then ask for a separate decision.
use super::{Panel, Session, input::Failure};
use iris_app::resources::{
    ReadError, ReadPurpose, ReadSource,
    hls::{MAX_MANIFEST_BYTES, MAX_SEGMENT_BYTES, MAX_SEGMENTS, MAX_VOD_BYTES, Plan, Vod},
    strong_http_revision,
};
use iris_plugin_host::webdav::Target;

#[cfg(test)]
mod tests;

pub(super) fn manifest(session: &Session, row: usize) -> bool {
    session.rows().get(row).is_some_and(|item| {
        matches!(&item.target, Target::File { url, .. } if url.path().rsplit_once('.')
            .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("m3u8")))
    })
}

pub(in crate::ui::sources) fn offered(session: &Session, row: usize) -> bool {
    let Some(Target::File {
        size: Some(size),
        etag: Some(tag),
        ..
    }) = session.rows().get(row).map(|item| &item.target)
    else {
        return false;
    };
    if *size == 0 || !strong_http_revision(tag) {
        return false;
    }
    if manifest(session, row) {
        session.confirmed_local() && *size <= MAX_MANIFEST_BYTES as u64
    } else {
        *size <= super::MAX_BYTES
    }
}

impl Panel {
    pub(in crate::ui::sources) fn manifest_selected(&self) -> bool {
        self.session
            .as_ref()
            .zip(self.selected)
            .is_some_and(|(session, row)| manifest(session, row))
    }
}

struct Segment {
    index: usize,
    size: u64,
}

// No URL joins or display-name matches. A missing, duplicate or unversioned
// object invalidates the whole plan. Never request a directory refresh here.
fn resolve(session: &Session, names: &[String]) -> Result<(Vec<Segment>, u64), Failure> {
    if !session.confirmed_local() || !(1..=MAX_SEGMENTS).contains(&names.len()) {
        return Err(Failure::Hls);
    }
    let folder = session.folder().url().as_str();
    let mut segments = Vec::with_capacity(names.len());
    let mut total = 0u64;
    for name in names {
        let mut found = None;
        for (index, item) in session.rows().iter().enumerate() {
            let Target::File { url, size, etag } = &item.target else {
                continue;
            };
            if url.as_str().strip_prefix(folder) != Some(name.as_str()) {
                continue;
            }
            let (Some(size), Some(tag)) = (*size, etag.as_deref()) else {
                return Err(Failure::Hls);
            };
            if found.is_some()
                || !(1..=MAX_SEGMENT_BYTES as u64).contains(&size)
                || !strong_http_revision(tag)
            {
                return Err(Failure::Hls);
            }
            found = Some(Segment { index, size });
        }
        let segment = found.ok_or(Failure::Hls)?;
        total = total
            .checked_add(segment.size)
            .filter(|&size| size <= MAX_VOD_BYTES as u64)
            .ok_or(Failure::Hls)?;
        segments.push(segment);
    }
    Ok((segments, total))
}

pub(in crate::ui::sources) struct Playlist {
    plan: Plan,
    pub(super) revision: u64,
    listing: (u64, u64),
    row: usize,
    segments: Vec<Segment>,
    total: u64,
}

impl Playlist {
    pub(super) fn review(
        session: &Session,
        row: usize,
        plan: Plan,
        revision: u64,
    ) -> Result<Self, Failure> {
        plan.check()?;
        if !manifest(session, row) || !offered(session, row) {
            return Err(Failure::Hls);
        }
        let (segments, total) = resolve(session, plan.names())?;
        Ok(Self {
            plan,
            revision,
            listing: session.listing_id(),
            row,
            segments,
            total,
        })
    }

    pub(in crate::ui::sources) fn summary(&self, english: bool) -> String {
        if english {
            format!(
                "Manifest duration {:.3} s. {} segments totaling {} bytes from the same directory.",
                self.plan.duration().as_secs_f64(),
                self.segments.len(),
                self.total
            )
        } else {
            format!(
                "清单声明时长 {:.3} 秒。以下 {} 段共 {} 字节，均来自同一目录。",
                self.plan.duration().as_secs_f64(),
                self.segments.len(),
                self.total
            )
        }
    }

    pub(in crate::ui::sources) fn entries(&self) -> impl Iterator<Item = (&str, u64)> {
        self.plan
            .names()
            .iter()
            .zip(&self.segments)
            .map(|(name, segment)| (name.as_str(), segment.size))
    }

    pub(super) fn approve(
        self,
        session: &mut Session,
        row: usize,
        source: &ReadSource,
    ) -> Result<Vod, Failure> {
        self.plan.check()?;
        if session.listing_id() != self.listing
            || row != self.row
            || source.identity().source != session.id()
            || !self.plan.authorized_by(source)
        {
            return Err(ReadError::Changed.into());
        }
        // Each selection remains bound to this session. Vod links these
        // exact grants to the manifest so cancellation also aborts a segment.
        let mut handles = Vec::with_capacity(self.segments.len());
        for segment in self.segments {
            let file = session.open(segment.index).map_err(|_| Failure::Hls)?;
            handles.push(
                file.source
                    .grant(ReadPurpose::Open, 0..file.size, file.expires)?,
            );
        }
        let vod = self.plan.approve(handles).map_err(Failure::hls)?;
        if vod.total_bytes() != self.total {
            return Err(ReadError::Changed.into());
        }
        vod.check()?;
        Ok(vod)
    }
}
