//! Native OLE drop target for payloads GPUI's file-only drop pipeline cannot
//! express: browser image and link drags deliver URL text, while Chromium's
//! `CF_HDROP` is a delayed virtual download that is still empty at drag-enter.
//!
//! GPUI 0.3.0 resolves only `CF_HDROP` paths during `DragEnter`, so URL drags
//! never reach Iris's open-media pipeline. Replacing the window's registered
//! target keeps real file drops routed exactly as before and turns dropped
//! `http(s)` URLs into the same network-media open used by the Open URL dialog.

use std::cell::Cell;
use std::path::PathBuf;
use std::ptr;
use std::rc::Rc;
use std::sync::OnceLock;

use windows::Win32::Foundation::{POINTL, S_OK};
use windows::Win32::System::Com::{
    DVASPECT_CONTENT, FORMATETC, IDataObject, STGMEDIUM, TYMED_HGLOBAL,
};
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{
    CF_HDROP, CF_UNICODETEXT, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE, IDropTarget,
    IDropTarget_Impl, RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
use windows::core::{Ref, Result, implement, w};

use super::hwnd;
use crate::platform::{ExternalDropEvent, ExternalDropPayload, dropped_url_from_text};

/// `DragQueryFileW` index that returns the number of dropped files.
const DRAGDROP_GET_FILES_COUNT: u32 = 0xFFFF_FFFF;

/// Releases a storage medium obtained from `IDataObject::GetData` exactly once.
struct Medium(STGMEDIUM);

impl Drop for Medium {
    fn drop(&mut self) {
        // SAFETY: the medium came from `GetData` and has not been released yet.
        unsafe { ReleaseStgMedium(&mut self.0) };
    }
}

/// Registered clipboard formats browsers use to offer a dragged image or link.
#[derive(Clone, Copy)]
struct UrlFormats {
    url: Option<u16>,
    uri_list: Option<u16>,
    moz_url: Option<u16>,
}

fn registered_format(name: windows::core::PCWSTR) -> Option<u16> {
    // SAFETY: `name` is a NUL-terminated static UTF-16 literal.
    let id = unsafe { RegisterClipboardFormatW(name) };
    u16::try_from(id).ok().filter(|&id| id != 0)
}

fn url_formats() -> UrlFormats {
    static FORMATS: OnceLock<UrlFormats> = OnceLock::new();
    *FORMATS.get_or_init(|| UrlFormats {
        url: registered_format(w!("UniformResourceLocatorW")),
        uri_list: registered_format(w!("text/uri-list")),
        moz_url: registered_format(w!("text/x-moz-url")),
    })
}

#[derive(Clone, Copy)]
enum TextEncoding {
    Utf16,
    Utf8,
}

fn decode_utf16(bytes: &[u8]) -> String {
    let (pairs, _) = bytes.as_chunks::<2>();
    let units: Vec<u16> = pairs
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .take_while(|&unit| unit != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

fn decode_text(bytes: &[u8], encoding: TextEncoding) -> String {
    match encoding {
        TextEncoding::Utf16 => decode_utf16(bytes),
        TextEncoding::Utf8 => String::from_utf8_lossy(bytes)
            .trim_end_matches('\0')
            .to_owned(),
    }
}

fn format_etc(format: u16) -> FORMATETC {
    FORMATETC {
        cfFormat: format,
        ptd: ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

/// Copies an eagerly rendered `HGLOBAL` clipboard/text block. Delayed formats
/// (Chromium's virtual image download) yield no global handle and return `None`.
fn global_bytes(data: &IDataObject, format: u16) -> Option<Vec<u8>> {
    let etc = format_etc(format);
    // SAFETY: `data` is a live IDataObject, `etc` is initialized, and the locked
    // block is copied before the medium is released by `Medium`'s drop.
    unsafe {
        if data.QueryGetData(&etc) != S_OK {
            return None;
        }
        let medium = Medium(data.GetData(&etc).ok()?);
        if medium.0.tymed != TYMED_HGLOBAL.0 as u32 {
            return None;
        }
        let handle = medium.0.u.hGlobal;
        if handle.0.is_null() {
            return None;
        }
        let block = GlobalLock(handle).cast::<u8>();
        if block.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(block, GlobalSize(handle)).to_vec();
        let _ = GlobalUnlock(handle);
        Some(bytes)
    }
}

fn format_text(data: &IDataObject, format: u16, encoding: TextEncoding) -> Option<String> {
    let bytes = global_bytes(data, format)?;
    let text = decode_text(&bytes, encoding);
    (!text.is_empty()).then_some(text)
}

fn dropped_url(data: &IDataObject) -> Option<String> {
    let formats = url_formats();
    let candidates = [
        formats.url.map(|id| (id, TextEncoding::Utf16)),
        formats.uri_list.map(|id| (id, TextEncoding::Utf8)),
        formats.moz_url.map(|id| (id, TextEncoding::Utf16)),
        Some((CF_UNICODETEXT.0, TextEncoding::Utf16)),
    ];
    candidates
        .into_iter()
        .flatten()
        .find_map(|(format, encoding)| dropped_url_from_text(&format_text(data, format, encoding)?))
}

fn dropped_paths(data: &IDataObject) -> Vec<PathBuf> {
    let etc = format_etc(CF_HDROP.0);
    // SAFETY: `data` is live; `DragQueryFileW` reads only while the medium is held
    // by `Medium`, and each returned buffer is sized from the reported length.
    unsafe {
        if data.QueryGetData(&etc) != S_OK {
            return Vec::new();
        }
        let Ok(medium) = data.GetData(&etc) else {
            return Vec::new();
        };
        let medium = Medium(medium);
        if medium.0.tymed != TYMED_HGLOBAL.0 as u32 || medium.0.u.hGlobal.0.is_null() {
            return Vec::new();
        }
        let hdrop = HDROP(medium.0.u.hGlobal.0);
        let count = DragQueryFileW(hdrop, DRAGDROP_GET_FILES_COUNT, None);
        let mut paths = Vec::with_capacity(count as usize);
        for index in 0..count {
            let len = DragQueryFileW(hdrop, index, None) as usize;
            if len == 0 {
                continue;
            }
            let mut buffer = vec![0u16; len + 1];
            let written = DragQueryFileW(hdrop, index, Some(buffer.as_mut_slice()));
            if written == 0 {
                continue;
            }
            if let Ok(text) = String::from_utf16(&buffer[..written as usize]) {
                paths.push(PathBuf::from(text));
            }
        }
        paths
    }
}

/// URL text wins over `CF_HDROP` because browsers offer a virtual/delayed
/// download there while still providing the image or link URL eagerly.
fn extract_payload(data: &IDataObject) -> Option<ExternalDropPayload> {
    if let Some(url) = dropped_url(data) {
        return Some(ExternalDropPayload::Url(url));
    }
    let paths = dropped_paths(data);
    (!paths.is_empty()).then_some(ExternalDropPayload::Files(paths))
}

struct DropTargetState {
    on_event: Box<dyn Fn(ExternalDropEvent)>,
    hover: Cell<bool>,
}

impl DropTargetState {
    fn set_hover(&self, active: bool) {
        if self.hover.replace(active) != active {
            (self.on_event)(ExternalDropEvent::Hover(active));
        }
    }
}

#[implement(IDropTarget)]
struct IrisDropTarget {
    state: Rc<DropTargetState>,
}

#[allow(non_snake_case)]
impl IDropTarget_Impl for IrisDropTarget_Impl {
    fn DragEnter(
        &self,
        pdataobj: Ref<'_, IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        _pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let accepted = pdataobj.ok().ok().and_then(extract_payload).is_some();
        // SAFETY: OLE passes a valid `pdweffect` out-parameter to every callback.
        unsafe {
            *effect = if accepted {
                DROPEFFECT_COPY
            } else {
                DROPEFFECT_NONE
            };
        }
        self.state.set_hover(accepted);
        Ok(())
    }

    fn DragOver(
        &self,
        _keys: MODIFIERKEYS_FLAGS,
        _pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        // SAFETY: OLE passes a valid `pdweffect` out-parameter to every callback.
        unsafe {
            *effect = if self.state.hover.get() {
                DROPEFFECT_COPY
            } else {
                DROPEFFECT_NONE
            };
        }
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        self.state.set_hover(false);
        Ok(())
    }

    fn Drop(
        &self,
        pdataobj: Ref<'_, IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        _pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        // Re-read on drop: Chromium may render the delayed `CF_HDROP` download
        // while the drag is over the window, and some sources only expose the
        // URL formats once the drop is committed.
        let payload = pdataobj.ok().ok().and_then(extract_payload);
        // SAFETY: OLE passes a valid `pdweffect` out-parameter to every callback.
        unsafe {
            *effect = if payload.is_some() {
                DROPEFFECT_COPY
            } else {
                DROPEFFECT_NONE
            };
        }
        let was_hovered = self.state.hover.replace(false);
        if let Some(payload) = payload {
            (self.state.on_event)(ExternalDropEvent::Drop(payload));
        } else if was_hovered {
            (self.state.on_event)(ExternalDropEvent::Hover(false));
        }
        Ok(())
    }
}

pub(crate) fn install_external_drop_target(
    window: &gpui::Window,
    on_event: impl Fn(ExternalDropEvent) + 'static,
) {
    let Some(window_hwnd) = hwnd(window) else {
        log::warn!("cannot install native drop target: missing Win32 HWND");
        return;
    };
    let target: IDropTarget = IrisDropTarget {
        state: Rc::new(DropTargetState {
            on_event: Box::new(on_event),
            hover: Cell::new(false),
        }),
    }
    .into();
    // SAFETY: `window_hwnd` is the live top-level HWND on the UI thread and OLE
    // was initialized by the GPUI platform. Revoking first releases GPUI's
    // file-only target, which Windows otherwise keeps as the sole drop target.
    unsafe {
        let _ = RevokeDragDrop(window_hwnd);
        if let Err(error) = RegisterDragDrop(window_hwnd, &target) {
            log::warn!("failed to register native drop target: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::mem::ManuallyDrop;
    use std::path::PathBuf;
    use std::rc::Rc;

    use windows::Win32::Foundation::{E_INVALIDARG, E_NOTIMPL, E_OUTOFMEMORY, HGLOBAL, S_OK};
    use windows::Win32::System::Com::{
        DVASPECT_CONTENT, FORMATETC, IAdviseSink, IDataObject, IDataObject_Impl, IEnumFORMATETC,
        IEnumSTATDATA, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
    };
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    use windows::Win32::System::Ole::{CF_HDROP, CF_UNICODETEXT};
    use windows::core::{Error, HRESULT, Ref, Result, implement};

    use super::{TextEncoding, decode_text, extract_payload, registered_format, url_formats};
    use crate::platform::ExternalDropPayload;

    struct FakeFormat {
        format: u16,
        /// `None` simulates a delayed medium (Chromium's virtual image download at drag-enter).
        bytes: Option<Vec<u8>>,
    }

    #[implement(IDataObject)]
    struct FakeDataObject {
        formats: Rc<Vec<FakeFormat>>,
    }

    impl FakeDataObject {
        fn find(&self, pformatetc: *const FORMATETC) -> Option<&FakeFormat> {
            // SAFETY: OLE passes a valid FORMATETC pointer to IDataObject methods.
            let etc = unsafe { &*pformatetc };
            self.formats
                .iter()
                .find(|entry| entry.format == etc.cfFormat && etc.dwAspect == DVASPECT_CONTENT.0)
        }
    }

    #[allow(non_snake_case)]
    impl IDataObject_Impl for FakeDataObject_Impl {
        fn GetData(&self, pformatetcin: *const FORMATETC) -> Result<STGMEDIUM> {
            let Some(entry) = self.find(pformatetcin) else {
                return Err(Error::from(E_INVALIDARG));
            };
            let Some(bytes) = &entry.bytes else {
                return Ok(STGMEDIUM {
                    tymed: 0,
                    u: STGMEDIUM_0 {
                        hGlobal: HGLOBAL::default(),
                    },
                    pUnkForRelease: ManuallyDrop::new(None),
                });
            };
            // SAFETY: the block is allocated, filled and unlocked before ownership
            // moves to the returned medium, which `ReleaseStgMedium` frees.
            let handle = unsafe {
                let handle = GlobalAlloc(GMEM_MOVEABLE, bytes.len())
                    .map_err(|_| Error::from(E_OUTOFMEMORY))?;
                let locked = GlobalLock(handle);
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), locked.cast::<u8>(), bytes.len());
                let _ = GlobalUnlock(handle);
                handle
            };
            Ok(STGMEDIUM {
                tymed: TYMED_HGLOBAL.0 as u32,
                u: STGMEDIUM_0 { hGlobal: handle },
                pUnkForRelease: ManuallyDrop::new(None),
            })
        }

        fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> Result<()> {
            Err(Error::from(E_NOTIMPL))
        }

        fn QueryGetData(&self, pformatetc: *const FORMATETC) -> HRESULT {
            if self.find(pformatetc).is_some() {
                S_OK
            } else {
                E_INVALIDARG
            }
        }

        fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, _: *mut FORMATETC) -> HRESULT {
            E_NOTIMPL
        }

        fn SetData(
            &self,
            _: *const FORMATETC,
            _: *const STGMEDIUM,
            _: windows::core::BOOL,
        ) -> Result<()> {
            Err(Error::from(E_NOTIMPL))
        }

        fn EnumFormatEtc(&self, _: u32) -> Result<IEnumFORMATETC> {
            Err(Error::from(E_NOTIMPL))
        }

        fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<'_, IAdviseSink>) -> Result<u32> {
            Err(Error::from(E_NOTIMPL))
        }

        fn DUnadvise(&self, _: u32) -> Result<()> {
            Err(Error::from(E_NOTIMPL))
        }

        fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> {
            Err(Error::from(E_NOTIMPL))
        }
    }

    fn object(entries: Vec<FakeFormat>) -> IDataObject {
        FakeDataObject {
            formats: Rc::new(entries),
        }
        .into()
    }

    fn wide(text: &str) -> Vec<u8> {
        text.encode_utf16()
            .chain([0u16])
            .flat_map(u16::to_le_bytes)
            .collect()
    }

    fn hdrop(paths: &[&str]) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend(20u32.to_le_bytes());
        bytes.extend(0i32.to_le_bytes());
        bytes.extend(0i32.to_le_bytes());
        bytes.extend(0i32.to_le_bytes());
        bytes.extend(1i32.to_le_bytes());
        for path in paths {
            for unit in path.encode_utf16() {
                bytes.extend(unit.to_le_bytes());
            }
            bytes.extend(0u16.to_le_bytes());
        }
        bytes.extend(0u16.to_le_bytes());
        bytes
    }

    #[test]
    fn utf16_text_stops_at_terminator() {
        let bytes: Vec<u8> = "https://example.invalid/a.jpg"
            .encode_utf16()
            .chain([0u16])
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(
            decode_text(&bytes, TextEncoding::Utf16),
            "https://example.invalid/a.jpg"
        );
    }

    #[test]
    fn utf8_text_drops_trailing_nul() {
        assert_eq!(
            decode_text(b"https://example.invalid/a.jpg\0", TextEncoding::Utf8),
            "https://example.invalid/a.jpg"
        );
    }

    #[test]
    fn browser_image_drag_uses_url_when_cf_hdrop_is_delayed() {
        let url = "https://private-user-images.githubusercontent.com/1/a.jpg?jwt=token";
        let data = object(vec![
            FakeFormat {
                format: CF_HDROP.0,
                bytes: None,
            },
            FakeFormat {
                format: registered_format(windows::core::w!("UniformResourceLocatorW")).unwrap(),
                bytes: Some(wide(url)),
            },
        ]);
        assert_eq!(
            extract_payload(&data),
            Some(ExternalDropPayload::Url(url.to_string()))
        );
    }

    #[test]
    fn uri_list_skips_comments_and_plain_text_does_not_shadow_files() {
        let uri_list = object(vec![FakeFormat {
            format: url_formats().uri_list.unwrap(),
            bytes: Some(b"# dragged image\r\nhttps://cdn.example.invalid/pic.png\r\n".to_vec()),
        }]);
        assert_eq!(
            extract_payload(&uri_list),
            Some(ExternalDropPayload::Url(
                "https://cdn.example.invalid/pic.png".to_string()
            ))
        );

        let files = object(vec![
            FakeFormat {
                format: CF_UNICODETEXT.0,
                bytes: Some(wide("file:///tmp/a.jpg")),
            },
            FakeFormat {
                format: CF_HDROP.0,
                bytes: Some(hdrop(&["C:\\tmp\\a.jpg", "C:\\tmp\\b.mp4"])),
            },
        ]);
        assert_eq!(
            extract_payload(&files),
            Some(ExternalDropPayload::Files(vec![
                PathBuf::from("C:\\tmp\\a.jpg"),
                PathBuf::from("C:\\tmp\\b.mp4"),
            ]))
        );
    }

    #[test]
    fn plain_text_drop_is_rejected() {
        let data = object(vec![FakeFormat {
            format: CF_UNICODETEXT.0,
            bytes: Some(wide("not a url")),
        }]);
        assert_eq!(extract_payload(&data), None);
    }
}
