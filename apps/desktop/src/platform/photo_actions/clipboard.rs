use super::{CancelToken, HAS_SYSTEM_ACTIONS, Photo, native, png};
use std::io::{self, ErrorKind};

/// A prepared payload is single use and can only be released to the same
/// review and file revision. Prepare it before taking clipboard ownership.
pub(crate) struct Clipboard {
    photo: Photo,
    grant: CancelToken,
    data: native::Payload,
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
            photo: photo.clone(),
            grant: grant.clone(),
            data,
        })
    }

    pub(crate) fn file(photo: &Photo, grant: &CancelToken) -> io::Result<Self> {
        photo.verify(grant)?;
        let data = native::Payload::file(photo).ok_or(ErrorKind::Unsupported)?;
        Ok(Self {
            photo: photo.clone(),
            grant: grant.clone(),
            data,
        })
    }

    pub(crate) fn publish(
        self,
        source: &Photo,
        token: &CancelToken,
        before: Option<u64>,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) -> bool {
        if (HAS_SYSTEM_ACTIONS && before.is_none())
            || source != &self.photo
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
