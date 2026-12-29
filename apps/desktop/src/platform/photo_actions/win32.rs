//! Recycle-only integration. The Shell receives a single IShellItem with a
//! progress sink that revalidates that exact object at PreDeleteItem.
use super::{CancelToken, Photo, recycle::Recycle};
use std::{
    ffi::OsString,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};
use windows::{
    Win32::{
        Foundation::E_ABORT,
        Storage::FileSystem::GetDriveTypeW,
        System::Com::{
            CLSCTX_ALL, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
            CoInitializeEx, CoTaskMemFree, CoUninitialize,
        },
        UI::Shell::{
            FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOFX_EARLYFAILURE,
            FOFX_NOSKIPJUNCTIONS, FOFX_RECYCLEONDELETE, FileOperation, IFileOperation,
            IFileOperationProgressSink, IFileOperationProgressSink_Impl, IShellItem,
            SHCreateItemFromParsingName, SIGDN_FILESYSPATH, TSF_DELETE_RECYCLE_IF_POSSIBLE,
        },
    },
    core::{ComObject, Error, HRESULT, PCWSTR, Ref, Result, implement},
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    SPI_SETDESKWALLPAPER, SPIF_SENDCHANGE, SPIF_UPDATEINIFILE, SystemParametersInfoW,
};

mod clipboard;
pub(super) use clipboard::{Payload, clipboard_epoch};

fn disk_path(path: &Path) -> Option<Vec<u16>> {
    let raw = path.to_str()?;
    let regular = raw.strip_prefix(r"\\?\").unwrap_or(raw);
    let bytes = regular.as_bytes();
    if bytes.len() < 4
        || !bytes[0].is_ascii_alphabetic()
        || &bytes[1..3] != b":\\"
        || regular[3..].contains([':', '\0', '/'])
    {
        return None;
    }
    let mut wide: Vec<_> = Path::new(regular).as_os_str().encode_wide().collect();
    // Never let the legacy Shell surface truncate an extended path.
    if wide.len() >= 260 {
        return None;
    }
    let root = [wide[0], wide[1], wide[2], 0];
    const FIXED_DISK: u32 = 3;
    // SAFETY: the drive root is a complete NUL-terminated string.
    if unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } != FIXED_DISK {
        return None;
    }
    wide.push(0);
    Some(wide)
}

pub(super) fn local_volume(path: &Path) -> bool {
    disk_path(path).is_some()
}

fn same_item(photo: &Photo, item: &IShellItem, cancel: &CancelToken) -> bool {
    // SAFETY: the item is borrowed from a live COM apartment. Copy and
    // release the Shell-allocated path before performing further checks.
    let path = unsafe {
        let Ok(name) = item.GetDisplayName(SIGDN_FILESYSPATH) else {
            return false;
        };
        if name.is_null() {
            return false;
        }
        let copied = PathBuf::from(OsString::from_wide(name.as_wide()));
        CoTaskMemFree(Some(name.0.cast()));
        copied
    };
    let Some(expected) = disk_path(photo.path()) else {
        return false;
    };
    disk_path(&path).as_ref() == Some(&expected) && photo.verify(cancel).is_ok()
}

#[implement(IFileOperationProgressSink)]
struct RecycleOnlySink {
    photo: Photo,
    cancel: CancelToken,
    receipt: Recycle,
}

#[allow(non_snake_case)]
impl IFileOperationProgressSink_Impl for RecycleOnlySink_Impl {
    fn StartOperations(&self) -> Result<()> {
        Ok(())
    }

    fn FinishOperations(&self, result: HRESULT) -> Result<()> {
        if result.is_err() {
            self.receipt.refuse();
        }
        Ok(())
    }

    fn PreRenameItem(
        &self,
        _dwflags: u32,
        _psiitem: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
    ) -> Result<()> {
        self.receipt.refuse();
        Err(Error::from(E_ABORT))
    }

    fn PostRenameItem(
        &self,
        _dwflags: u32,
        _psiitem: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
        _hrrename: HRESULT,
        _psinewlycreated: Ref<'_, IShellItem>,
    ) -> Result<()> {
        Ok(())
    }

    fn PreMoveItem(
        &self,
        _dwflags: u32,
        _psiitem: Ref<'_, IShellItem>,
        _psidestinationfolder: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
    ) -> Result<()> {
        self.receipt.refuse();
        Err(Error::from(E_ABORT))
    }

    fn PostMoveItem(
        &self,
        _dwflags: u32,
        _psiitem: Ref<'_, IShellItem>,
        _psidestinationfolder: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
        _hrmove: HRESULT,
        _psinewlycreated: Ref<'_, IShellItem>,
    ) -> Result<()> {
        Ok(())
    }

    fn PreCopyItem(
        &self,
        _dwflags: u32,
        _psiitem: Ref<'_, IShellItem>,
        _psidestinationfolder: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
    ) -> Result<()> {
        self.receipt.refuse();
        Err(Error::from(E_ABORT))
    }

    fn PostCopyItem(
        &self,
        _dwflags: u32,
        _psiitem: Ref<'_, IShellItem>,
        _psidestinationfolder: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
        _hrcopy: HRESULT,
        _psinewlycreated: Ref<'_, IShellItem>,
    ) -> Result<()> {
        Ok(())
    }

    fn PreDeleteItem(&self, dwflags: u32, item: Ref<'_, IShellItem>) -> Result<()> {
        let recycle = dwflags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 != 0;
        if !self.receipt.begin(recycle, || {
            item.as_ref()
                .is_some_and(|p| same_item(&self.photo, p, &self.cancel))
        }) {
            return Err(Error::from(E_ABORT));
        }
        Ok(())
    }

    fn PostDeleteItem(
        &self,
        _dwflags: u32,
        _psiitem: Ref<'_, IShellItem>,
        hrdelete: HRESULT,
        psinewlycreated: Ref<'_, IShellItem>,
    ) -> Result<()> {
        self.receipt
            .result(hrdelete.is_ok(), psinewlycreated.is_some());
        Ok(())
    }

    fn PreNewItem(
        &self,
        _dwflags: u32,
        _psidestinationfolder: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
    ) -> Result<()> {
        self.receipt.refuse();
        Err(Error::from(E_ABORT))
    }

    fn PostNewItem(
        &self,
        _dwflags: u32,
        _psidestinationfolder: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
        _psztemplatename: &PCWSTR,
        _dwfileattributes: u32,
        _hrnew: HRESULT,
        _psinewitem: Ref<'_, IShellItem>,
    ) -> Result<()> {
        Ok(())
    }

    fn UpdateProgress(&self, _iworktotal: u32, _iworksofar: u32) -> Result<()> {
        Ok(())
    }

    fn ResetTimer(&self) -> Result<()> {
        Ok(())
    }

    fn PauseTimer(&self) -> Result<()> {
        Ok(())
    }

    fn ResumeTimer(&self) -> Result<()> {
        Ok(())
    }
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: constructed once per successful CoInitializeEx on this thread.
        unsafe { CoUninitialize() }
    }
}

fn recycle(photo: &Photo, cancel: &CancelToken, path: &[u16]) -> Result<bool> {
    // SAFETY: path is a live NUL-terminated local path. The STA outlives all
    // COM values and the progress sink is registered before any operation.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).ok()?;
        let _sta = Apartment;
        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
        op.SetOperationFlags(
            FOF_ALLOWUNDO
                | FOF_NOCONFIRMATION
                | FOF_SILENT
                | FOF_NOERRORUI
                | FOFX_RECYCLEONDELETE
                | FOFX_EARLYFAILURE
                | FOFX_NOSKIPJUNCTIONS,
        )?;
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(path.as_ptr()), None)?;
        if !same_item(photo, &item, cancel) {
            return Ok(false);
        }
        let guard = ComObject::new(RecycleOnlySink {
            photo: photo.clone(),
            cancel: cancel.clone(),
            receipt: Recycle::default(),
        });
        let sink: IFileOperationProgressSink = guard.to_interface();
        let cookie = op.Advise(&sink)?;
        let result = op
            .DeleteItem(&item, None)
            .and_then(|_| op.PerformOperations());
        let aborted = op.GetAnyOperationsAborted();
        op.Unadvise(cookie)?;
        result?;
        Ok(!aborted?.as_bool() && guard.receipt.confirmed())
    }
}

pub(super) fn trash(photo: &Photo, cancel: &CancelToken) -> bool {
    let Some(path) = disk_path(photo.path()) else {
        return false;
    };
    // GPUI's background worker may already be MTA. Do not change the
    // apartment of a pooled thread or continue after COM setup failure.
    let source = photo.clone();
    let grant = cancel.clone();
    iris_base::rt::spawn_thread(iris_base::rt::ThreadRole::PhotoRecycle, move || {
        !grant.is_cancelled() && recycle(&source, &grant, &path).unwrap_or(false)
    })
    .ok()
    .and_then(|task| task.join().ok())
    .unwrap_or(false)
}

pub(super) fn wallpaper(photo: &Photo, cancel: &CancelToken) -> bool {
    let Some(mut path) = disk_path(photo.path()) else {
        return false;
    };
    if photo.verify(cancel).is_err() {
        return false;
    }
    // SAFETY: the API reads this validated UTF-16 path synchronously.
    unsafe {
        SystemParametersInfoW(
            SPI_SETDESKWALLPAPER,
            0,
            path.as_mut_ptr().cast(),
            SPIF_UPDATEINIFILE | SPIF_SENDCHANGE,
        ) != 0
    }
}
