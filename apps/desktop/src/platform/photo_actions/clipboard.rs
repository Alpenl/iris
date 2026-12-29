use super::{CancelToken, HAS_SYSTEM_ACTIONS, Photo, native, png};
use iris_app::LoadId;
use std::io::{self, ErrorKind};

/// A prepared payload is single use and can only be released to the same
/// review and file revision. Prepare it before taking clipboard ownership.
pub(crate) struct Clipboard {
    owner: Owner,
    grant: CancelToken,
    data: native::Payload,
}

enum Owner {
    Photo(Photo),
    Frame(LoadId),
}

impl Clipboard {
    pub(crate) fn pixels(
        photo: &Photo,
        width: u32,
        height: u32,
        bgra: &[u8],
        grant: &CancelToken,
    ) -> io::Result<Self> {
        let bytes = png(photo, width, height, bgra, grant)?;
        let data =
            native::Payload::pixels(bytes, width, height, bgra).ok_or(ErrorKind::Unsupported)?;
        Ok(Self {
            owner: Owner::Photo(photo.clone()),
            grant: grant.clone(),
            data,
        })
    }

    pub(crate) fn file(photo: &Photo, grant: &CancelToken) -> io::Result<Self> {
        photo.verify(grant)?;
        let data = native::Payload::file(photo).ok_or(ErrorKind::Unsupported)?;
        Ok(Self {
            owner: Owner::Photo(photo.clone()),
            grant: grant.clone(),
            data,
        })
    }

    pub(super) fn frame(
        owner: LoadId,
        width: u32,
        height: u32,
        bgra: &[u8],
        grant: &CancelToken,
    ) -> io::Result<Self> {
        let png = super::save::encode_png(width, height, bgra, grant)?;
        let data =
            native::Payload::pixels(png, width, height, bgra).ok_or(ErrorKind::Unsupported)?;
        Ok(Self {
            owner: Owner::Frame(owner),
            grant: grant.clone(),
            data,
        })
    }

    pub(crate) fn publish_frame(
        self,
        owner: LoadId,
        token: &CancelToken,
        before: Option<u64>,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) -> bool {
        matches!(&self.owner, Owner::Frame(id) if *id == owner)
            && self.publish_checked(None, token, before, window, cx)
    }

    pub(crate) fn publish(
        self,
        source: &Photo,
        token: &CancelToken,
        before: Option<u64>,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) -> bool {
        matches!(&self.owner, Owner::Photo(photo) if photo == source)
            && self.publish_checked(Some(source), token, before, window, cx)
    }

    fn publish_checked(
        self,
        source: Option<&Photo>,
        token: &CancelToken,
        before: Option<u64>,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) -> bool {
        if (HAS_SYSTEM_ACTIONS && before.is_none())
            || !self.grant.same_token(token)
            || token.is_cancelled()
            || !window.is_window_active()
            || native::clipboard_epoch() != before
        {
            return false;
        }
        self.data
            .publish(source, token, before.unwrap_or_default(), window, cx)
    }
}
