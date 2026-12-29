//! Reuse the app's link/metadata encoders. Only a verified snapshot can
//! publish, and the picker grants a single previously absent file.
use super::{
    Access, DbError, LocalBoxFuture, Markers, Player, Row, Target, digest, profile_error, valid,
};
use iris_base::{
    fs_util::new_file::{NewFile, PendingFile, content_sha256},
    rt::CancelToken,
};
use iris_data::db::Collection;
use std::{
    io,
    path::{Component, Path},
    time::Duration,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Format {
    Markdown,
    Ffmetadata,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RenderError {
    Unavailable,
    TitleContinuation,
}

impl Format {
    pub(crate) fn file_name(self) -> &'static str {
        match self {
            Self::Markdown => "Iris-markers.md",
            Self::Ffmetadata => "Iris-markers.ffmetadata",
        }
    }

    /// Run on the background executor. Do not repair a picker result, change
    /// its suffix, create parent directories or replace an existing file.
    pub(crate) fn stage(
        self,
        path: &Path,
        text: &str,
        token: &CancelToken,
    ) -> io::Result<PendingFile> {
        let invalid = io::ErrorKind::InvalidInput;
        let parent = path.parent().ok_or(invalid)?;
        let name = path.file_name().ok_or(invalid)?;
        if token.is_cancelled()
            || !path.is_absolute()
            || path.as_os_str() != parent.join(name).as_os_str()
            || path.components().any(|part| part == Component::ParentDir)
            || !path.extension().is_some_and(|ext| {
                ext.eq_ignore_ascii_case(
                    Path::new(self.file_name()).extension().unwrap_or_default(),
                )
            })
            || path.to_str().is_none_or(|s| {
                iris_base::text::has_control_or_bidi(s) || s.contains(['\u{2028}', '\u{2029}'])
            })
        {
            return Err(invalid.into());
        }
        let parent = crate::startup::resolve_local(parent).ok_or(invalid)?;
        let target = NewFile::selected(&parent.join(name))?;
        if token.is_cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let mut stage = target.stage(text.len() as u64, Some(content_sha256(text.as_bytes())))?;
        stage.append(text.as_bytes())?;
        Ok(stage)
    }
}

impl Row {
    /// The ordinal is a display fallback for unnamed marks, never an ID.
    /// An explicit single selection must not silently widen to all annotations.
    pub(crate) fn render(
        &self,
        format: Format,
        player: &Player,
        selected: Option<&str>,
        chapters: &[Duration],
    ) -> Result<String, RenderError> {
        // Decode the exact record checked at commit. A caller cannot pair a
        // recent revision with an old marker list from the same cut.
        let items = self
            .decode(self.target, player)
            .ok_or(RenderError::Unavailable)?;
        let mut export = Markers::new(self.target.media, &self.digest, self.duration)
            .ok_or(RenderError::Unavailable)?;
        for (index, item) in items.items().iter().enumerate() {
            if selected.is_some_and(|id| item.id != id) {
                continue;
            }
            let mut mark = item.clone();
            // Whitespace is valid label data. Only an absent label uses the ordinal.
            if mark.label.is_empty() {
                mark.label = format!("Marker {}", index + 1);
            }
            if !export.insert(mark) {
                return Err(RenderError::Unavailable);
            }
        }
        let chapters: Vec<_> = chapters
            .iter()
            .filter(|time| selected.is_none() && **time <= self.duration)
            .filter_map(|time| Some((u64::try_from(time.as_millis()).ok()?, "")))
            .collect();
        if export.items().is_empty() && chapters.is_empty() {
            return Err(RenderError::Unavailable);
        }
        match format {
            Format::Markdown => Ok(export.markdown("Media Markers", &chapters)),
            Format::Ffmetadata => export
                .ffmetadata(&chapters)
                .ok_or(RenderError::TitleContinuation),
        }
    }
}

impl Access<'_> {
    /// The witness and the final no-replace publish share the profile queue
    /// with every marker edit. A second window cannot append between them.
    pub(crate) fn finish_markers(
        &self,
        player: &Player,
        target: Target,
        row: &Row,
        token: CancelToken,
        output: Option<PendingFile>,
    ) -> Option<LocalBoxFuture<'static, Result<(), DbError>>> {
        if !self.current(player, target)
            || !self.markers_ready()
            || row.target != target
            || player.state().duration != Some(row.duration)
        {
            return None;
        }
        let key = target.marker_key(player)?;
        let expected = row.record.as_ref().map(|record| record.revision);
        let original = row.digest.clone();
        let active = self.tracking.map(|tracking| tracking.row.active.clone());
        let pending = self.client.submit(move |db| {
            let allowed = || !token.is_cancelled() && valid(db, target, active.as_deref());
            if !allowed() || digest(db, target, active.as_deref())? != original {
                return Err(DbError::Stale);
            }
            if db.get(Collection::TimeMarkers, &key)?.map(|r| r.revision) != expected {
                return Err(DbError::Conflict);
            }
            if let Some(mut stage) = output {
                stage.publish(allowed).map_err(|_| DbError::Storage)?;
            } else if !allowed() {
                return Err(DbError::Stale);
            }
            Ok(())
        });
        Some(Box::pin(async move {
            pending
                .map_err(profile_error)?
                .recv()
                .await
                .map_err(profile_error)?
        }))
    }
}
