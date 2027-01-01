//! Capture one bounded, independently readable local HLS package. A rejected
//! response, target change or grant withdrawal discards the complete attempt.
use super::{DownloadError, NewFile, ReadError, ReadHandle};
use crate::resources::hls::{
    Plan,
    offline::{Capture, Intent, Selection, Summary},
};
use iris_base::fs_util::new_file::content_sha256;
use std::time::Duration;

pub struct HlsDownload {
    target: NewFile,
    capture: Capture,
}

impl HlsDownload {
    pub fn start(
        review: &Plan,
        selection: Selection,
        intent: Intent,
        target: NewFile,
    ) -> Result<Self, DownloadError> {
        target.check_space(selection.budget(intent)?)?;
        let capture = Capture::start(review, selection, intent, || target.check().is_ok());
        target.check()?;
        Ok(Self {
            target,
            capture: capture?,
        })
    }

    pub fn interval(&self) -> Option<Duration> {
        self.capture.interval()
    }

    pub fn check(&self) -> Result<(), DownloadError> {
        self.capture.check()?;
        self.target.check()?;
        Ok(())
    }

    pub fn matches_manifest(&self, url: &str) -> bool {
        self.capture.matches_manifest(url)
    }

    pub fn advance(
        mut self,
        root: ReadHandle,
        resolve: impl FnOnce(&[String]) -> Result<Vec<ReadHandle>, ReadError>,
    ) -> Result<Self, DownloadError> {
        self.target.check()?;
        let capture = self
            .capture
            .advance(root, resolve, || self.target.check().is_ok());
        self.target.check()?;
        self.capture = capture?;
        Ok(self)
    }

    /// The desktop checks the chosen WebVTT with its real caption parser.
    /// Only the verified ZIP is written. No partial file is resumable.
    pub fn finish(self, accepts: impl FnOnce(&str) -> bool) -> Result<Summary, DownloadError> {
        let Self { target, capture } = self;
        target.check()?;
        let encoded = capture.encode(|| target.check().is_ok(), accepts);
        target.check()?;
        let (bytes, summary) = encoded?;
        let mut file = target.stage(summary.bytes, Some(content_sha256(&bytes)))?;
        for chunk in bytes.chunks(super::MAX_READ_BYTES) {
            capture.check()?;
            file.append(chunk)?;
        }
        file.publish(|| capture.check().is_ok()).map_err(|err| {
            capture
                .check()
                .err()
                .map_or_else(|| DownloadError::from(err), DownloadError::from)
        })?;
        Ok(summary)
    }
}
