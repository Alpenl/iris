//! Only a plugin-authorized, host-owned `ReadSource` reaches the offline PDF
//! renderer. The decoder receives a revocable page request, never a directory,
//! pathname, or URL.
use crate::platform::pdf::{MAX_INPUT_BYTES, PdfEngine};
use iris_app::{
    document::{DocumentError, DocumentView, MAX_PAGE_EDGE, PageRequest, PageResult},
    resources::{ReadError, ReadPurpose, ReadSource},
};
use iris_base::rt::CancelToken;
use std::{sync::Arc, time::Instant};

#[derive(Clone)]
pub(super) struct Input {
    source: Arc<ReadSource>,
    size: u64,
}

pub(super) enum Open {
    Authorized(Arc<ReadSource>, u64),
    Split(Input),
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
    ) -> Result<(Input, DocumentView), DocumentError> {
        check(owner, expires)?;
        let input = match self {
            Self::Authorized(source, size) => {
                if !(1..=MAX_INPUT_BYTES).contains(&size) {
                    return Err(DocumentError::Size);
                }
                if source.profile_id() != profile || source.size() != size {
                    return Err(ReadError::Denied.into());
                }
                source.revoke_with(owner)?;
                Input { source, size }
            }
            Self::Split(input) => input,
        };
        check(owner, expires)?;
        let reader = input
            .source
            .grant(ReadPurpose::Open, 0..input.size, expires)?;
        if reader.identity().profile != profile || reader.size() != input.size {
            return Err(ReadError::Denied.into());
        }
        let view = DocumentView::open(reader)?;
        check(owner, expires)?;
        Ok((input, view))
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
    use iris_app::{document::PageTarget, resources::ResourceId};
    use iris_base::fs_util::{open_regular_file, selected_file::SelectedFile};
    use std::{fs, time::Duration};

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
        let make = || Arc::new(ReadSource::from_bytes(id, Arc::from(&bytes[..])));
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
        assert_eq!(
            Open::Authorized(make(), MAX_INPUT_BYTES + 1)
                .run(2, until, &owner)
                .err(),
            Some(DocumentError::Size)
        );
        let (input, mut left) = Open::Authorized(make(), size)
            .run(2, until, &owner)
            .unwrap();
        let (_, mut right) = Open::Split(input).run(2, until, &owner).unwrap();
        let pending = left.request(PageTarget::Number(3)).unwrap();
        let other = right.request(PageTarget::Number(80)).unwrap();
        assert_eq!((pending.page(), other.page()), (3, 80));
        let peer = CancelToken::new();
        let (_, mut independent) = Open::Authorized(make(), size).run(2, until, &peer).unwrap();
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
    fn extensionless_local_read_source_opens_splits_detects_tampering_and_honors_revocation() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().canonicalize().unwrap();
        let path = dir.join("extensionless-pdf");
        let original = b"%PDF-1.7\nselected-body";
        fs::write(&path, original).unwrap();
        let file = open_regular_file(&path).unwrap().unwrap();
        let selected = SelectedFile::new(file).unwrap();
        let id = ResourceId {
            profile: 2,
            account: 0,
            source: 11,
            object: 22,
            revision: 1,
            representation: 0,
        };
        let source = Arc::new(ReadSource::from_file(id, selected).unwrap().no_store());
        let size = original.len() as u64;
        let until = Instant::now() + Duration::from_secs(60);
        let owner = CancelToken::new();

        let (input, mut first) = Open::Authorized(Arc::clone(&source), size)
            .run(2, until, &owner)
            .unwrap();
        let (_, mut second) = Open::Split(input).run(2, until, &owner).unwrap();
        assert_eq!(first.identity(), second.identity());
        assert_eq!(first.identity().profile, 2);

        // Unavailable engine delivers zero pixels and fails cleanly.
        let request = first.request(PageTarget::First).unwrap();
        let (failed, image) = render(PdfEngine::default(), request);
        assert!(image.is_none());
        assert_eq!(first.commit(failed), Err(DocumentError::Render));
        assert!(first.page().is_none());

        // In-place file modification fails on the next read and revokes the source.
        fs::write(&path, b"%PDF-1.7\nmodified-on-disk-body").unwrap();
        let job = second.request(PageTarget::First).unwrap();
        assert!(job.read_at(0, 5).is_err());

        // Cancelling owner blocks any new open immediately.
        owner.cancel();
        assert_eq!(
            Open::Authorized(source, size).run(2, until, &owner).err(),
            Some(ReadError::Revoked.into())
        );
    }
}
