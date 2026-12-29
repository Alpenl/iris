use super::{super::formats, CancelToken, Photo, disk_path};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::ptr;
use windows::core::w;
use windows_sys::Win32::{
    Foundation::{ERROR_SUCCESS, GetLastError, GlobalFree, HGLOBAL, HWND, SetLastError},
    System::{
        DataExchange::{
            CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardSequenceNumber,
            OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
        },
        Memory::{GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalUnlock},
        Ole::{CF_DIBV5, CF_HDROP},
    },
};

struct Block(HGLOBAL);

// SAFETY: the global block is movable, process-owned and unlocked when
// returned from new. It has exactly one owner until a successful handoff.
unsafe impl Send for Block {}

impl Block {
    fn new(parts: &[&[u8]]) -> Option<Self> {
        let size = parts
            .iter()
            .try_fold(0_usize, |n, part| n.checked_add(part.len()))?;
        // SAFETY: the destination is a distinct allocation large enough for
        // all parts. No pointer escapes the interval guarded by GlobalLock.
        unsafe {
            let handle = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, size);
            if handle.is_null() {
                return None;
            }
            let block = Self(handle);
            let mut dst = GlobalLock(handle).cast::<u8>();
            if dst.is_null() {
                return None;
            }
            for bytes in parts {
                ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
                dst = dst.add(bytes.len());
            }
            SetLastError(ERROR_SUCCESS);
            if GlobalUnlock(handle) != 0 || GetLastError() != ERROR_SUCCESS {
                return None;
            }
            Some(block)
        }
    }

    fn release(mut self, format: u32) -> bool {
        // SAFETY: called only by publish with an open, owned clipboard.
        if unsafe { SetClipboardData(format, self.0) }.is_null() {
            return false;
        }
        self.0 = ptr::null_mut();
        true
    }
}

impl Drop for Block {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: this block has not been handed to the clipboard.
            unsafe {
                GlobalFree(self.0);
            }
        }
    }
}

pub(in crate::platform::photo_actions) struct Payload(Vec<(u32, Block)>);

impl Payload {
    pub(in crate::platform::photo_actions) fn pixels(
        png: Vec<u8>,
        width: u32,
        height: u32,
        bgra: &[u8],
    ) -> Option<Self> {
        let header = formats::dib_header(width, height, bgra.len())?;
        // SAFETY: w! produces a NUL-terminated format name.
        let format = unsafe { RegisterClipboardFormatW(w!("PNG").0) };
        if format == 0 {
            return None;
        }
        Some(Self(vec![
            (format, Block::new(&[&png])?),
            (CF_DIBV5.into(), Block::new(&[&header, bgra])?),
        ]))
    }

    pub(in crate::platform::photo_actions) fn file(photo: &Photo) -> Option<Self> {
        let bytes = formats::file_list(&disk_path(photo.path())?)?;
        // SAFETY: request copy semantics only, never a cut or move.
        let effect = unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect").0) };
        if effect == 0 {
            return None;
        }
        Some(Self(vec![
            (effect, Block::new(&[&1_u32.to_le_bytes()])?),
            (CF_HDROP.into(), Block::new(&[&bytes])?),
        ]))
    }

    pub(in crate::platform::photo_actions) fn publish(
        self,
        photo: Option<&Photo>,
        token: &CancelToken,
        expected: u64,
        window: &gpui::Window,
        _: &mut gpui::App,
    ) -> bool {
        let Ok(handle) = HasWindowHandle::window_handle(window) else {
            return false;
        };
        let RawWindowHandle::Win32(owner) = handle.as_raw() else {
            return false;
        };
        if token.is_cancelled() || photo.is_some_and(|p| p.verify(token).is_err()) {
            return false;
        }
        // SAFETY: owner is a live window on this thread. The exclusive
        // clipboard lock is acquired before the final sequence check.
        unsafe {
            if OpenClipboard(owner.hwnd.get() as HWND) == 0 {
                return false;
            }
            let sent = locked_epoch() == Some(expected)
                && !token.is_cancelled()
                && EmptyClipboard() != 0
                && self
                    .0
                    .into_iter()
                    .all(|(format, block)| block.release(format));
            CloseClipboard() != 0 && sent
        }
    }
}

fn locked_epoch() -> Option<u64> {
    // SAFETY: the caller has opened the clipboard. A sequence of zero is
    // ambiguous. Accept only an empty, successfully enumerated clipboard.
    unsafe {
        let epoch = GetClipboardSequenceNumber();
        if epoch != 0 {
            return Some(u64::from(epoch));
        }
        SetLastError(ERROR_SUCCESS);
        (EnumClipboardFormats(0) == 0 && GetLastError() == ERROR_SUCCESS).then_some(0)
    }
}

pub(in crate::platform::photo_actions) fn clipboard_epoch() -> Option<u64> {
    // SAFETY: this is a read-only sequence query. A NULL owner is never
    // used when emptying the clipboard or writing a payload.
    unsafe {
        let epoch = GetClipboardSequenceNumber();
        if epoch != 0 {
            return Some(u64::from(epoch));
        }
        if OpenClipboard(ptr::null_mut()) == 0 {
            return None;
        }
        let result = locked_epoch();
        if CloseClipboard() == 0 {
            return None;
        }
        result
    }
}
