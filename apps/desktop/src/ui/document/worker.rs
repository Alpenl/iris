//! Only the host-selected local file reaches the source adapter. The decoder
//! receives a revocable page request, never a directory, pathname or URL.
use crate::{
    platform::pdf::{MAX_INPUT_BYTES, PdfEngine},
    startup,
};
use iris_app::{
    document::{DocumentError, DocumentView, LocalPdf, MAX_PAGE_EDGE, PageRequest, PageResult},
    resources::{ReadError, ResourceId},
};
use iris_base::{fs_util::FileStamp, rt::CancelToken};
use std::{
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};

pub(super) fn open(
    path: &Path,
    profile: u64,
    expires: Instant,
    owner: &CancelToken,
) -> Result<(LocalPdf, DocumentView), DocumentError> {
    if owner.is_cancelled()
        || !path.is_absolute()
        || startup::resolve_local(path).as_deref() != Some(path)
    {
        return Err(DocumentError::Source);
    }
    let stamp = FileStamp::read(path)
        .ok()
        .flatten()
        .ok_or(DocumentError::Source)?;
    if stamp.len() > MAX_INPUT_BYTES {
        return Err(DocumentError::Size);
    }
    // Process-local only. A second open is a new grant, even for the same
    // object. Revisions and FileStamp checks never rely on a title or size.
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let revision = NEXT
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_add(1))
        .map_err(|_| DocumentError::Source)?;
    let (source, object) = stamp.object_id().ok_or(DocumentError::Source)?;
    let id = ResourceId {
        profile,
        account: 0,
        source,
        object,
        revision,
        representation: 0,
    };
    let local = LocalPdf::load(id, path, stamp)?;
    if owner.is_cancelled() {
        return Err(ReadError::Revoked.into());
    }
    let view = local.open_view(expires)?;
    Ok((local, view))
}

pub(super) fn render(
    engine: PdfEngine,
    request: PageRequest,
) -> (PageResult, Option<image::RgbaImage>) {
    let mut pixels = None;
    let result = request.check().and_then(|()| {
        let page = engine.render(&request)?;
        request.check()?;
        // GPUI expects BGRA bytes in an RGBA container. Copy once on this
        // worker; the application retains the committed page across retries.
        if page.bgra.len() > MAX_PAGE_EDGE as usize * MAX_PAGE_EDGE as usize * 4 {
            return Err(DocumentError::InvalidResult);
        }
        pixels = image::RgbaImage::from_raw(page.width, page.height, page.bgra.clone());
        if pixels.is_none() {
            return Err(DocumentError::InvalidResult);
        }
        Ok(page)
    });
    (request.finish(result), pixels)
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_app::document::PageTarget;
    use std::{fs, time::Duration};

    #[test]
    fn only_a_current_regular_selection_reaches_the_engine() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().canonicalize().unwrap();
        let path = dir.join("静态 文档.pdf");
        fs::write(&path, b"%PDF-1.4\nselected").unwrap();
        let until = Instant::now() + Duration::from_secs(60);
        let owner = CancelToken::new();
        assert!(open(&dir, 2, until, &owner).is_err());
        let (local, mut first) = open(&path, 2, until, &owner).unwrap();
        let mut other = local.open_view(until).unwrap();
        assert_eq!(first.identity(), other.identity());
        assert_eq!(first.identity().profile, 2);

        // Failure of an unavailable engine must not deliver even one pixel.
        let request = first.request(PageTarget::First).unwrap();
        let (failed, image) = render(PdfEngine::default(), request);
        assert!(image.is_none());
        assert_eq!(first.commit(failed), Err(DocumentError::Render));
        assert!(first.page().is_none());

        let job = other.request(PageTarget::First).unwrap();
        fs::write(&path, b"%PDF-1.5\nreplacement").unwrap();
        assert!(job.check().is_err());
        assert!(first.request(PageTarget::First).is_err());
        let (_, fresh) = open(&path, 2, until, &owner).unwrap();
        assert_ne!(first.identity().revision, fresh.identity().revision);
        owner.cancel();
        assert!(open(&path, 2, until, &owner).is_err());
    }
}
