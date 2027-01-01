//! The manifest can propose names, never authorize a URL. Resolve every name
//! against this already listed WebDAV page, then ask for a separate decision.
use super::{Panel, Session, input::Failure};
use iris_app::resources::{
    ReadError, ReadPurpose, ReadSource,
    hls::{MAX_MANIFEST_BYTES, MAX_SEGMENT_BYTES, MAX_SEGMENTS, MAX_VOD_BYTES, Plan, Segments},
    strong_http_revision,
};
use iris_plugin_host::webdav::Target;

#[cfg(test)]
mod tests;

pub(in crate::ui::sources) fn manifest(session: &Session, row: usize) -> bool {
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
    let mut segments = Vec::with_capacity(names.len());
    let mut total = 0u64;
    for name in names {
        let index = session.unique_leaf_row(name).ok_or(Failure::Hls)?;
        let Target::File {
            size: Some(size),
            etag: Some(tag),
            ..
        } = &session.rows()[index].target
        else {
            return Err(Failure::Hls);
        };
        let size = *size;
        if !(1..=MAX_SEGMENT_BYTES as u64).contains(&size) || !strong_http_revision(tag) {
            return Err(Failure::Hls);
        }
        total = total
            .checked_add(size)
            .filter(|&sum| sum <= MAX_VOD_BYTES as u64)
            .ok_or(Failure::Hls)?;
        segments.push(Segment { index, size });
    }
    Ok((segments, total))
}

pub(in crate::ui::sources) struct Playlist {
    plan: Plan,
    pub(in crate::ui::sources) revision: u64,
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

    pub(in crate::ui::sources) fn live(&self) -> bool {
        self.plan.live_sequence().is_some()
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

    fn check_selection(
        &self,
        session: &Session,
        row: usize,
        source: &ReadSource,
    ) -> Result<(), ReadError> {
        self.plan.check()?;
        if session.listing_id() != self.listing
            || row != self.row
            || source.identity().source != session.id()
            || !self.plan.authorized_by(source)
        {
            return Err(ReadError::Changed);
        }
        Ok(())
    }

    #[cfg(feature = "devtools")]
    pub(in crate::ui::sources) fn for_download(
        self,
        session: &mut Session,
        row: usize,
        source: &ReadSource,
        caption: Option<usize>,
    ) -> Result<(Plan, iris_app::resources::hls::offline::Selection), ReadError> {
        self.check_selection(session, row, source)?;
        let root = download_file(session, row)?;
        let segments = self
            .segments
            .into_iter()
            .map(|item| download_file(session, item.index))
            .collect::<Result<_, _>>()?;
        let subtitle = caption.map(|i| download_file(session, i)).transpose()?;
        Ok((
            self.plan,
            iris_app::resources::hls::offline::Selection {
                root,
                segments,
                subtitle,
            },
        ))
    }

    pub(super) fn approve(
        self,
        session: &mut Session,
        row: usize,
        source: &ReadSource,
    ) -> Result<Segments, Failure> {
        self.check_selection(session, row, source)?;
        // Each selection remains bound to this session. Segments links these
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

/// Run each refresh on the I/O executor with the original, non-renewable
/// session. Re-listing can reorder the directory, so never retain row indices.
pub(super) struct Feed {
    pub cursor: iris_app::resources::hls::LiveCursor,
    pub writer: iris_media::LiveWriter,
}

fn refresh_manifest(
    session: &mut Session,
    matches: impl Fn(&str) -> bool,
) -> Result<usize, Failure> {
    let listing = session
        .request(session.folder().clone())
        .and_then(|r| r.run())
        .map_err(|_| Failure::Hls)?;
    session.receive(listing).map_err(|_| Failure::Hls)?;
    let mut roots = session
        .rows()
        .iter()
        .enumerate()
        .filter_map(|(i, item)| match &item.target {
            Target::File { url, .. } if matches(url.as_str()) => Some(i),
            _ => None,
        });
    let row = roots.next().ok_or(Failure::Hls)?;
    if roots.next().is_some() || !offered(session, row) {
        return Err(Failure::Hls);
    }
    Ok(row)
}

#[cfg(feature = "devtools")]
fn download_file(
    session: &mut Session,
    row: usize,
) -> Result<iris_app::resources::ReadHandle, ReadError> {
    if !session.confirmed_local() || session.is_authenticated() {
        return Err(ReadError::Denied);
    }
    let file = session.select(row).map_err(|_| ReadError::Denied)?;
    file.source
        .grant(ReadPurpose::Download, 0..file.size, file.expires)
}

#[cfg(feature = "devtools")]
pub(in crate::ui::sources) fn advance_recording(
    session: &mut Session,
    save: iris_app::download::HlsDownload,
) -> Result<iris_app::download::HlsDownload, iris_app::download::DownloadError> {
    save.check()?;
    let row = refresh_manifest(session, |url| save.matches_manifest(url))
        .map_err(|_| ReadError::Changed)?;
    let root = download_file(session, row)?;
    save.advance(root, |names| {
        let (segments, _) = resolve(session, names).map_err(|_| ReadError::Changed)?;
        segments
            .into_iter()
            .map(|item| download_file(session, item.index))
            .collect()
    })
}

impl Feed {
    fn refresh(&mut self, session: &mut Session) -> Result<Vec<u8>, Failure> {
        self.cursor.check()?;
        let row = refresh_manifest(session, |url| self.cursor.matches_manifest(url))?;
        let file = session.open(row).map_err(|_| Failure::Hls)?;
        let plan = Plan::open(
            file.source
                .grant(ReadPurpose::Open, 0..file.size, file.expires)?,
        )?;
        let review = Playlist::review(session, row, plan, 0)?;
        let group = review.approve(session, row, &file.source)?;
        Ok(self.cursor.advance(&group)?)
    }

    pub(super) async fn run(
        mut self: Box<Self>,
        mut session: Session,
        executor: gpui::BackgroundExecutor,
    ) {
        use iris_media::Push;
        use std::time::Duration;
        let mut idle = 0;
        loop {
            executor.timer(self.cursor.interval()).await;
            let refreshed;
            (self, session, refreshed) = executor
                .spawn(async move {
                    let result = self.refresh(&mut session);
                    (self, session, result)
                })
                .await;
            let Ok(mut bytes) = refreshed else { return };
            if bytes.is_empty() {
                idle += 1;
                if idle >= 3 {
                    return;
                }
                continue;
            }
            idle = 0;
            loop {
                if self.cursor.check().is_err() {
                    return;
                }
                match self.writer.push(bytes) {
                    Push::Queued => break,
                    Push::Closed => return,
                    Push::Full(pending) => {
                        bytes = pending;
                        executor.timer(Duration::from_millis(100)).await;
                    }
                }
            }
        }
    }
}
