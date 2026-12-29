//! Only the host-selected local file reaches the source adapter. The decoder
//! receives a revocable page request, never a directory, pathname or URL.
use crate::{
    platform::pdf::{MAX_INPUT_BYTES, PdfEngine},
    startup,
};
use iris_app::{
    document::{DocumentError, DocumentView, LocalPdf, MAX_PAGE_EDGE, PageRequest, PageResult},
    resources::{ReadError, ReadPurpose, ReadSource, ResourceId},
};
use iris_base::{fs_util::FileStamp, rt::CancelToken};
use std::{
    path::PathBuf,
    sync::Arc,
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};

/// Metadata only. The path and stamp never leave the host. A review is
/// consumed by exactly one approval in the window where it was displayed.
pub(super) struct Review {
    path: PathBuf,
    stamp: FileStamp,
    owner: CancelToken,
}

impl Review {
    pub(super) fn size(&self) -> u64 {
        self.stamp.len()
    }
}

#[derive(Clone)]
pub(super) enum Input {
    Local(LocalPdf),
    Authorized(Arc<ReadSource>, u64),
}

pub(super) enum Open {
    ReviewLocal(PathBuf),
    Approve(Review),
    Authorized(ReadSource, u64),
    Split(Input),
}

pub(super) enum Loaded {
    Review(Review),
    Ready(Input, DocumentView),
}

fn check(owner: &CancelToken, expires: Instant) -> Result<(), DocumentError> {
    if owner.is_cancelled() {
        return Err(ReadError::Revoked.into());
    }
    if Instant::now() >= expires {
        return Err(ReadError::Expired.into());
    }
    Ok(())
}

impl Open {
    pub(super) fn run(
        self,
        profile: u64,
        expires: Instant,
        owner: &CancelToken,
    ) -> Result<Loaded, DocumentError> {
        check(owner, expires)?;
        let input = match self {
            Self::ReviewLocal(path) => {
                if !path.is_absolute()
                    || !path
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
                    || startup::resolve_local(&path).as_deref() != Some(path.as_path())
                {
                    return Err(DocumentError::Source);
                }
                let stamp = FileStamp::read(&path)
                    .ok()
                    .flatten()
                    .ok_or(DocumentError::Source)?;
                if !(1..=MAX_INPUT_BYTES).contains(&stamp.len()) {
                    return Err(DocumentError::Size);
                }
                check(owner, expires)?;
                return Ok(Loaded::Review(Review {
                    path,
                    stamp,
                    owner: owner.clone(),
                }));
            }
            Self::Approve(review) => {
                if !owner.same_token(&review.owner) {
                    return Err(ReadError::Denied.into());
                }
                let Review { path, stamp, .. } = review;
                if startup::resolve_local(&path).as_deref() != Some(path.as_path()) {
                    return Err(DocumentError::Source);
                }
                let (source, object) = stamp.object_id().ok_or(DocumentError::Source)?;
                // Never reuse a revision across windows or independent opens.
                static NEXT: AtomicU64 = AtomicU64::new(1);
                let revision = NEXT
                    .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_add(1))
                    .map_err(|_| DocumentError::Source)?;
                let id = ResourceId {
                    profile,
                    account: 0,
                    source,
                    object,
                    revision,
                    representation: 0,
                };
                check(owner, expires)?;
                // LocalPdf compares the reviewed stamp before and after reading.
                Input::Local(LocalPdf::load(id, &path, stamp)?)
            }
            Self::Authorized(source, size) => {
                if !(1..=MAX_INPUT_BYTES).contains(&size) {
                    return Err(DocumentError::Size);
                }
                source.revoke_with(owner)?;
                Input::Authorized(Arc::new(source), size)
            }
            Self::Split(input) => input,
        };
        check(owner, expires)?;
        let view = match &input {
            Input::Local(local) => local.open_view(expires)?,
            Input::Authorized(source, size) => {
                let reader = source.grant(ReadPurpose::Open, 0..*size, expires)?;
                if reader.identity().profile != profile || reader.size() != *size {
                    return Err(ReadError::Denied.into());
                }
                DocumentView::open(reader)?
            }
        };
        check(owner, expires)?;
        Ok(Loaded::Ready(input, view))
    }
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
    use std::{fs, path::Path, time::Duration};

    fn review(path: &Path, expires: Instant, owner: &CancelToken) -> Result<Review, DocumentError> {
        let Loaded::Review(review) = Open::ReviewLocal(path.to_owned()).run(2, expires, owner)?
        else {
            panic!("review cannot return a reader")
        };
        Ok(review)
    }

    fn open(
        path: &Path,
        profile: u64,
        expires: Instant,
        owner: &CancelToken,
    ) -> Result<(LocalPdf, DocumentView), DocumentError> {
        let request = Open::Approve(review(path, expires, owner)?);
        let Loaded::Ready(Input::Local(local), view) = request.run(profile, expires, owner)? else {
            panic!("approval must open exactly one local file")
        };
        Ok((local, view))
    }

    #[test]
    fn review_does_not_probe_bytes_or_follow_another_window_or_replacement() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().canonicalize().unwrap();
        let path = dir.join("选中的.PDF");
        fs::write(&path, b"not a PDF").unwrap();
        let owner = CancelToken::new();
        let until = Instant::now() + Duration::from_secs(60);
        let reviewed = review(&path, until, &owner).unwrap();
        assert_eq!(reviewed.size(), 9);
        assert_eq!(
            Open::Approve(reviewed).run(2, until, &owner).err(),
            Some(DocumentError::NotPdf)
        );
        let denied = Open::Approve(review(&path, until, &owner).unwrap());
        assert_eq!(
            denied.run(2, until, &CancelToken::new()).err(),
            Some(ReadError::Denied.into())
        );
        let expired = Open::Approve(review(&path, until, &owner).unwrap());
        assert_eq!(
            expired.run(2, Instant::now(), &owner).err(),
            Some(ReadError::Expired.into())
        );
        let replaced = Open::Approve(review(&path, until, &owner).unwrap());
        fs::write(&path, b"%PDF-1.4\nnew").unwrap();
        assert_eq!(
            replaced.run(2, until, &owner).err(),
            Some(ReadError::Changed.into())
        );
        let denied = Open::Approve(review(&path, until, &owner).unwrap());
        owner.cancel();
        assert_eq!(
            denied.run(2, until, &owner).err(),
            Some(ReadError::Revoked.into())
        );
        let pptx = dir.join("样本.pptx");
        fs::rename(path, &pptx).unwrap();
        assert!(review(&pptx, until, &CancelToken::new()).is_err());
    }

    #[test]
    fn selected_source_requires_exact_authority_and_drops_both_panes_on_revocation() {
        let id = ResourceId {
            profile: 2,
            account: 0,
            source: 3,
            object: 4,
            revision: 5,
            representation: 6,
        };
        let bytes = b"%PDF-1.4\nfrozen";
        let make = || ReadSource::from_bytes(id, Arc::from(&bytes[..]));
        let size = bytes.len() as u64;
        let until = Instant::now() + Duration::from_secs(60);
        let owner = CancelToken::new();
        for (profile, selected) in [(1, size), (2, size - 1)] {
            assert_eq!(
                Open::Authorized(make(), selected)
                    .run(profile, until, &owner)
                    .err(),
                Some(ReadError::Denied.into())
            );
        }
        let Loaded::Ready(input, mut left) = Open::Authorized(make(), size)
            .run(2, until, &owner)
            .unwrap()
        else {
            panic!()
        };
        let Loaded::Ready(_, mut right) = Open::Split(input).run(2, until, &owner).unwrap() else {
            panic!()
        };
        let pending = left.request(PageTarget::Number(3)).unwrap();
        let other = right.request(PageTarget::Number(80)).unwrap();
        assert_eq!((pending.page(), other.page()), (3, 80));
        let peer = CancelToken::new();
        let Loaded::Ready(_, mut independent) =
            Open::Authorized(make(), size).run(2, until, &peer).unwrap()
        else {
            panic!()
        };
        owner.cancel();
        assert_eq!(pending.check(), Err(ReadError::Revoked.into()));
        assert_eq!(other.check(), Err(ReadError::Revoked.into()));
        assert_eq!(
            independent
                .request(PageTarget::First)
                .unwrap()
                .read_at(0, 5)
                .unwrap(),
            b"%PDF-"
        );
    }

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
