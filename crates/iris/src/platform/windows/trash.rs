//! Windows Recycle Bin integration via COM `IFileOperation` with `FOFX_RECYCLEONDELETE`
//! and a strict `IFileOperationProgressSink` guard that aborts any attempt to permanently
//! delete a file instead of recycling it.

use std::cell::Cell;
#[cfg(test)]
use std::cell::RefCell;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use iris_core::photo::transfer::LocalPhoto;
use windows::Win32::Foundation::E_ABORT;
#[cfg(test)]
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx,
};
#[cfg(test)]
use windows::Win32::UI::Shell::SIGDN_FILESYSPATH;
use windows::Win32::UI::Shell::{
    FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOFX_EARLYFAILURE,
    FOFX_NOSKIPJUNCTIONS, FOFX_RECYCLEONDELETE, FileOperation, IFileOperation,
    IFileOperationProgressSink, IFileOperationProgressSink_Impl, IShellItem,
    SHCreateItemFromParsingName, TSF_DELETE_RECYCLE_IF_POSSIBLE,
};
use windows::core::{Error, HRESULT, PCWSTR, Ref, Result, implement};

use super::ComScope;
use crate::platform::trash::{
    TrashError, classify_io_error, classify_windows_drive_type, classify_windows_trash_hr,
    normalize_windows_trash_wide_path,
};
use crate::platform::{ComInitAction, classify_com_init_hr};

const SHARING_RETRY_ATTEMPTS: usize = 3;
const SHARING_RETRY_DELAY: Duration = Duration::from_millis(25);

#[implement(IFileOperationProgressSink)]
#[derive(Default)]
struct RecycleOnlySink {
    blocked_permanent_delete: Cell<bool>,
    delete_hr: Cell<Option<HRESULT>>,
    recycled_into_bin: Cell<bool>,
    #[cfg(test)]
    recycled_path: RefCell<Option<PathBuf>>,
}

#[allow(non_snake_case)]
impl IFileOperationProgressSink_Impl for RecycleOnlySink_Impl {
    fn StartOperations(&self) -> Result<()> {
        Ok(())
    }

    fn FinishOperations(&self, _hrresult: HRESULT) -> Result<()> {
        Ok(())
    }

    fn PreRenameItem(
        &self,
        _dwflags: u32,
        _psiitem: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
    ) -> Result<()> {
        Ok(())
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
        Ok(())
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
        Ok(())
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

    fn PreDeleteItem(&self, dwflags: u32, _psiitem: Ref<'_, IShellItem>) -> Result<()> {
        // Hard safety gate: if Windows is about to permanently delete instead of
        // sending to the Recycle Bin, abort immediately before touching the file.
        if (dwflags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32) == 0 {
            self.blocked_permanent_delete.set(true);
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
        self.delete_hr.set(Some(hrdelete));
        self.recycled_into_bin.set(psinewlycreated.is_some());
        #[cfg(test)]
        if let Some(item) = psinewlycreated.as_ref() {
            // SAFETY: `item` is a live `IShellItem` borrowed for the callback; returned
            // PWSTR is copied immediately and freed with `CoTaskMemFree`.
            unsafe {
                if let Ok(name) = item.GetDisplayName(SIGDN_FILESYSPATH)
                    && !name.is_null()
                {
                    use std::ffi::OsString;
                    use std::os::windows::ffi::OsStringExt;
                    let path = PathBuf::from(OsString::from_wide(name.as_wide()));
                    CoTaskMemFree(Some(name.0.cast()));
                    *self.recycled_path.borrow_mut() = Some(path);
                }
            }
        }
        Ok(())
    }

    fn PreNewItem(
        &self,
        _dwflags: u32,
        _psidestinationfolder: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
    ) -> Result<()> {
        Ok(())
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

fn trash_once(
    source: &LocalPhoto,
    wide_nul: &[u16],
    cancelled: &AtomicBool,
) -> std::result::Result<Option<PathBuf>, TrashError> {
    if cancelled.load(Ordering::Acquire) {
        return Err(TrashError::Cancelled);
    }
    // Re-verify identity right before handing off to the Shell, then drop our handle
    // immediately so we never cause a sharing violation against ourselves.
    match source.open() {
        Ok(file) => drop(file),
        Err(err) => return Err(classify_io_error(&err)),
    }
    if cancelled.load(Ordering::Acquire) {
        return Err(TrashError::Cancelled);
    }

    // SAFETY: `IFileOperation` is a Shell STA COM object; `ComScope` balances only
    // `S_OK` / `S_FALSE` initializations and all COM interfaces drop before `_com`.
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    let need_uninit = match classify_com_init_hr(hr.0) {
        ComInitAction::ProceedAndUninit => true,
        ComInitAction::ProceedWithoutUninit => false,
        ComInitAction::Abort => {
            log::warn!(
                "CoInitializeEx failed before moving photo to Recycle Bin: 0x{:08x}",
                hr.0 as u32
            );
            return Err(TrashError::Failed);
        }
    };
    let _com = ComScope(need_uninit);

    // SAFETY: COM is initialized on this thread; `wide_nul` is NUL-terminated UTF-16
    // outliving `SHCreateItemFromParsingName`, and all COM interfaces drop before `_com`.
    unsafe {
        let op: IFileOperation = match CoCreateInstance(&FileOperation, None, CLSCTX_ALL) {
            Ok(op) => op,
            Err(err) => {
                log::warn!(
                    "creating IFileOperation failed: 0x{:08x}",
                    err.code().0 as u32
                );
                return Err(TrashError::Failed);
            }
        };
        let flags = FOF_ALLOWUNDO
            | FOF_NOCONFIRMATION
            | FOF_SILENT
            | FOF_NOERRORUI
            | FOFX_RECYCLEONDELETE
            | FOFX_EARLYFAILURE
            | FOFX_NOSKIPJUNCTIONS;
        if let Err(err) = op.SetOperationFlags(flags) {
            log::warn!(
                "IFileOperation::SetOperationFlags failed: 0x{:08x}",
                err.code().0 as u32
            );
            return Err(TrashError::Failed);
        }

        let sink_impl = windows::core::ComObject::new(RecycleOnlySink::default());
        let sink: IFileOperationProgressSink = sink_impl.to_interface();
        let cookie = match op.Advise(&sink) {
            Ok(cookie) => cookie,
            Err(err) => {
                log::warn!(
                    "IFileOperation::Advise failed: 0x{:08x}",
                    err.code().0 as u32
                );
                return Err(TrashError::Failed);
            }
        };

        let item_result: Result<IShellItem> =
            SHCreateItemFromParsingName(PCWSTR(wide_nul.as_ptr()), None);
        let item = match item_result {
            Ok(item) => item,
            Err(err) => {
                let _ = op.Unadvise(cookie);
                let code = err.code().0;
                log::warn!(
                    "SHCreateItemFromParsingName failed before Recycle Bin move: 0x{:08x}",
                    code as u32
                );
                return Err(classify_windows_trash_hr(code));
            }
        };

        if let Err(err) = op.DeleteItem(&item, None) {
            let _ = op.Unadvise(cookie);
            let code = err.code().0;
            log::warn!("IFileOperation::DeleteItem failed: 0x{:08x}", code as u32);
            return Err(classify_windows_trash_hr(code));
        }

        let perform_result = op.PerformOperations();
        let aborted = op
            .GetAnyOperationsAborted()
            .map(|b| b.as_bool())
            .unwrap_or(true);
        let _ = op.Unadvise(cookie);

        if sink_impl.blocked_permanent_delete.get() {
            log::warn!("aborted photo delete because volume does not support Recycle Bin");
            return Err(TrashError::UnsupportedVolume);
        }

        let item_hr = sink_impl.delete_hr.get();
        if let Some(hr_del) = item_hr
            && hr_del.is_err()
        {
            log::warn!(
                "moving photo to Recycle Bin failed in PostDeleteItem: 0x{:08x}",
                hr_del.0 as u32
            );
            return Err(classify_windows_trash_hr(hr_del.0));
        }

        if let Err(err) = perform_result {
            let code = err.code().0;
            log::warn!(
                "IFileOperation::PerformOperations failed: 0x{:08x}",
                code as u32
            );
            return Err(classify_windows_trash_hr(code));
        }

        if aborted || !sink_impl.recycled_into_bin.get() {
            log::warn!(
                "Recycle Bin move did not confirm recycled item (aborted={aborted}, recycled={})",
                sink_impl.recycled_into_bin.get()
            );
            return Err(if source.path().exists() {
                TrashError::UnsupportedVolume
            } else {
                TrashError::Failed
            });
        }

        #[cfg(test)]
        let recycled_path = sink_impl.recycled_path.borrow_mut().take();
        #[cfg(not(test))]
        let recycled_path = None;
        Ok(recycled_path)
    }
}

/// Moves `source` to the Windows Recycle Bin on a local fixed drive, with bounded
/// retry for transient sharing violations (e.g. a finishing thumbnail decode).
pub(in crate::platform) fn trash_local_photo(
    source: &LocalPhoto,
    cancelled: &AtomicBool,
) -> std::result::Result<(), TrashError> {
    trash_local_photo_returning_recycled(source, cancelled).map(|_| ())
}

fn trash_local_photo_returning_recycled(
    source: &LocalPhoto,
    cancelled: &AtomicBool,
) -> std::result::Result<Option<PathBuf>, TrashError> {
    let raw_wide: Vec<u16> = source.path().as_os_str().encode_wide().collect();
    let normalized = normalize_windows_trash_wide_path(&raw_wide)?;

    // SAFETY: `normalized.root_nul` is a valid NUL-terminated 3-char drive root (`C:\`).
    let drive_type = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetDriveTypeW(normalized.root_nul.as_ptr())
    };
    classify_windows_drive_type(drive_type)?;

    let mut attempt = 0;
    loop {
        match trash_once(source, &normalized.wide_nul, cancelled) {
            Ok(recycled) => return Ok(recycled),
            Err(TrashError::InUse) if attempt + 1 < SHARING_RETRY_ATTEMPTS => {
                attempt += 1;
                if cancelled.load(Ordering::Acquire) {
                    return Err(TrashError::Cancelled);
                }
                std::thread::sleep(SHARING_RETRY_DELAY);
            }
            Err(err) => return Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{File, OpenOptions};
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::Path;

    /// Cleans up ONLY the `$R...` recycled file (and its paired `$I...` metadata file)
    /// that this unit test itself just sent to `$Recycle.Bin`, keeping the host's
    /// Recycle Bin spotless.
    fn cleanup_test_recycled_entry(recycled_r_path: &Path) {
        let Some(name) = recycled_r_path.file_name().and_then(|n| n.to_str()) else {
            return;
        };
        let Some(parent) = recycled_r_path.parent() else {
            return;
        };
        if let Some(rest) = name.strip_prefix("$R") {
            let meta = parent.join(format!("$I{rest}"));
            let _ = std::fs::remove_file(meta);
        }
        let _ = std::fs::remove_file(recycled_r_path);
    }

    #[test]
    fn windows_trash_recycles_temp_photo_and_reports_in_use_when_locked() {
        let dir = std::env::temp_dir().join(format!("iris-win-trash-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // 1a. Shared-read lock (opened without FILE_SHARE_DELETE) reaches IFileOperation,
        //     fails with TrashError::InUse, and leaves the file intact on disk.
        let locked_path = dir.join("locked.jpg");
        std::fs::write(&locked_path, b"\xFF\xD8\xFF\xD9").unwrap();
        let locked_photo = LocalPhoto::capture(locked_path.clone(), None).unwrap();
        let _shared_read = OpenOptions::new()
            .read(true)
            .share_mode(windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ)
            .open(&locked_path)
            .unwrap();
        let cancelled = AtomicBool::new(false);
        assert_eq!(
            trash_local_photo(&locked_photo, &cancelled),
            Err(TrashError::InUse)
        );
        assert!(locked_path.is_file(), "locked photo must remain on disk");
        drop(_shared_read);

        // 1b. Exclusive lock (`share_mode(0)`) blocks `source.open()` inside `trash_once`
        //     and must still classify as `TrashError::InUse` (not `Changed`) while keeping the file.
        let _exclusive = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&locked_path)
            .unwrap();
        assert_eq!(
            trash_local_photo(&locked_photo, &cancelled),
            Err(TrashError::InUse)
        );
        assert!(
            locked_path.is_file(),
            "exclusively locked photo must remain on disk"
        );
        drop(_exclusive);

        // 2. Once unlocked, moving to Recycle Bin removes the original path and creates
        //    a verified `$R*` entry inside `$Recycle.Bin`.
        let recycled = trash_local_photo_returning_recycled(&locked_photo, &cancelled)
            .expect("unlocked local fixed-drive photo should move to Recycle Bin");
        assert!(
            !locked_path.exists(),
            "recycled photo should no longer exist at source path"
        );
        let recycled_path = recycled.expect("PostDeleteItem should report Recycle Bin item");
        assert!(
            recycled_path.is_file(),
            "recycled item should exist in Recycle Bin: {}",
            recycled_path.display()
        );
        cleanup_test_recycled_entry(&recycled_path);

        // 3. Non-photo file is rejected by LocalPhoto::capture before touching OS Trash.
        let txt_path = dir.join("notes.txt");
        File::create_new(&txt_path).unwrap();
        assert!(LocalPhoto::capture(txt_path.clone(), None).is_err());
        assert!(txt_path.is_file());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
