//! Windows startup modal dialogs, Safe Mode modifier probe, system locale,
//! known screenshot folder lookup, desktop background, and scoped Jump List cleanup.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use iris_core::photo::transfer::LocalPhoto;

use windows::Win32::{
    System::Com::{
        CLSCTX_ALL, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance,
        CoInitializeEx, CoTaskMemFree,
    },
    UI::{
        Input::KeyboardAndMouse::{GetAsyncKeyState, VK_SHIFT},
        Shell::{
            ApplicationDestinations, DesktopWallpaper, DestinationList, FOLDERID_Desktop,
            FOLDERID_Pictures, GetCurrentProcessExplicitAppUserModelID, IApplicationDestinations,
            ICustomDestinationList, IDesktopWallpaper, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
        },
        WindowsAndMessaging::{
            GetSystemMetrics, MB_DEFBUTTON1, MB_ICONERROR, MB_ICONWARNING, MB_OK, MB_SETFOREGROUND,
            MB_YESNOCANCEL, MessageBoxW, SM_CMONITORS,
        },
    },
};
use windows::core::{HSTRING, PCWSTR};

use super::ComScope;
use crate::platform::file_associations::strip_verbatim_prefix;
use crate::platform::{
    ComInitAction, SafeModePromptChoice, classify_com_init_hr, win32_messagebox_result_to_choice,
};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetUserDefaultLocaleName(lp_locale_name: *mut u16, cch_locale_name: i32) -> i32;
}

pub(in crate::platform) fn show_profile_error(message: &str) {
    let text = HSTRING::from(message);
    // SAFETY: Both UTF-16 strings are NUL-terminated and live until the
    // synchronous dialog returns. No owner window exists before GPUI starts.
    unsafe {
        if GetSystemMetrics(SM_CMONITORS) > 0 {
            let _ = MessageBoxW(
                None,
                PCWSTR(text.as_ptr()),
                windows::core::w!("Iris"),
                MB_OK | MB_ICONERROR,
            );
        }
    }
}

pub(in crate::platform) fn is_safe_mode_shift_held() -> bool {
    // SAFETY: `GetAsyncKeyState` is a stateless Win32 physical key query safe before GPUI starts.
    unsafe { (GetAsyncKeyState(i32::from(VK_SHIFT.0)) as u16 & 0x8000) != 0 }
}

pub(in crate::platform) fn prompt_safe_mode_choice(
    title: &str,
    body: &str,
) -> SafeModePromptChoice {
    let caption = HSTRING::from(title);
    let text = HSTRING::from(body);
    // SAFETY: Both UTF-16 strings are NUL-terminated and live until the
    // synchronous dialog returns. No owner window exists before GPUI starts.
    unsafe {
        if GetSystemMetrics(SM_CMONITORS) <= 0 {
            return SafeModePromptChoice::SafeMode;
        }
        let result = MessageBoxW(
            None,
            PCWSTR(text.as_ptr()),
            PCWSTR(caption.as_ptr()),
            MB_YESNOCANCEL | MB_ICONWARNING | MB_DEFBUTTON1 | MB_SETFOREGROUND,
        );
        win32_messagebox_result_to_choice(result.0)
    }
}

pub(in crate::platform) fn show_safe_mode_instance_conflict(title: &str, body: &str) {
    let caption = HSTRING::from(title);
    let text = HSTRING::from(body);
    // SAFETY: Both UTF-16 strings are NUL-terminated and live until the
    // synchronous dialog returns. No owner window exists before GPUI starts.
    unsafe {
        if GetSystemMetrics(SM_CMONITORS) > 0 {
            let _ = MessageBoxW(
                None,
                PCWSTR(text.as_ptr()),
                PCWSTR(caption.as_ptr()),
                MB_OK | MB_ICONWARNING | MB_SETFOREGROUND,
            );
        }
    }
}

pub(in crate::platform) fn system_locale_tag() -> Option<String> {
    // `LOCALE_NAME_MAX_LENGTH` is 85 UTF-16 code units including the NUL terminator.
    let mut buf = [0u16; 128];
    // SAFETY: `buf` provides 128 writable UTF-16 code units, matching the passed capacity.
    let written = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
    if written <= 0 {
        return None;
    }
    let cap = (written as usize).min(buf.len());
    let len = buf[..cap].iter().position(|&c| c == 0).unwrap_or(cap);
    let tag = String::from_utf16_lossy(&buf[..len]).trim().to_owned();
    (!tag.is_empty()).then_some(tag)
}

pub(in crate::platform) fn known_screenshot_dir() -> Option<PathBuf> {
    [FOLDERID_Pictures, FOLDERID_Desktop]
        .into_iter()
        .find_map(|id| {
            // SAFETY: `&id` is a known folder GUID; `name` is null-checked and freed via
            // `CoTaskMemFree` immediately after copying its NUL-terminated UTF-16 contents.
            unsafe {
                let name = SHGetKnownFolderPath(&id, KF_FLAG_DEFAULT, None).ok()?;
                if name.is_null() {
                    return None;
                }
                let path = PathBuf::from(OsString::from_wide(name.as_wide()));
                CoTaskMemFree(Some(name.0.cast()));
                path.is_dir().then_some(path)
            }
        })
}

struct CoTaskMemWide(windows::core::PWSTR);

impl Drop for CoTaskMemWide {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was allocated by `GetCurrentProcessExplicitAppUserModelID`.
            unsafe { CoTaskMemFree(Some(self.0.0.cast())) };
        }
    }
}

/// Sets the desktop picture on every monitor and keeps the user's fit setting. The shell makes
/// its own copy, which can take a while for large photos, so call this off the UI thread.
pub(crate) fn set_desktop_background(source: &LocalPhoto, cancelled: &AtomicBool) -> bool {
    // SAFETY: Either apartment works for this out-of-process shell object.
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let need_uninit = match classify_com_init_hr(hr.0) {
        ComInitAction::ProceedAndUninit => true,
        ComInitAction::ProceedWithoutUninit => false,
        ComInitAction::Abort => return false,
    };
    let _com = ComScope(need_uninit);
    // SAFETY: COM stays initialized until the interface has been released.
    let wallpaper =
        unsafe { CoCreateInstance::<_, IDesktopWallpaper>(&DesktopWallpaper, None, CLSCTX_ALL) };
    let wallpaper = match wallpaper {
        Ok(wallpaper) => wallpaper,
        Err(err) => {
            log::warn!(
                "creating desktop wallpaper interface failed: 0x{:08x}",
                err.code().0
            );
            return false;
        }
    };
    let path = source.path();
    // The shell does not parse the `\\?\` prefix that canonicalized paths carry.
    let file = path.to_str().map_or_else(
        || HSTRING::from(path.as_os_str()),
        |path| HSTRING::from(strip_verbatim_prefix(path).as_ref()),
    );
    // COM activation can block. Cancel up to the handoff; an in-flight SetWallpaper
    // cannot be revoked.
    crate::platform::photo_transfer::with_desktop_photo(source, cancelled, || {
        // SAFETY: A null monitor selects all displays. The path outlives the synchronous call.
        let result = unsafe { wallpaper.SetWallpaper(PCWSTR::null(), &file) };
        if let Err(err) = &result {
            log::warn!(
                "setting the desktop background failed: 0x{:08x}",
                err.code().0
            );
        }
        result.is_ok()
    })
}

/// Clears ONLY Iris's own taskbar Jump List (Automatic and Custom destinations) scoped
/// to Iris's current process / AppUserModelID without disturbing other apps' Recent Docs.
pub(in crate::platform) fn clear_os_recent_documents() {
    // SAFETY: `COINIT_APARTMENTTHREADED` matches GPUI's STA main thread; `RPC_E_CHANGED_MODE`
    // is handled without calling `CoUninitialize()` so existing MTA/STA state stays intact.
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let need_uninit = match classify_com_init_hr(hr.0) {
        ComInitAction::ProceedAndUninit => true,
        ComInitAction::ProceedWithoutUninit => false,
        ComInitAction::Abort => {
            log::debug!(
                "CoInitializeEx failed while clearing Windows Jump List: 0x{:08x}",
                hr.0 as u32
            );
            return;
        }
    };
    let _com = ComScope(need_uninit);

    // SAFETY: COM is initialized on this thread by `_com` (or caller's existing apartment);
    // `explicit_app_id` outlives `app_id_ptr` and all COM interfaces drop before `_com`.
    unsafe {
        let explicit_app_id = GetCurrentProcessExplicitAppUserModelID()
            .ok()
            .filter(|p| !p.is_null())
            .map(CoTaskMemWide);
        let app_id_ptr = explicit_app_id
            .as_ref()
            .map_or(PCWSTR::null(), |id| PCWSTR(id.0.0));

        match CoCreateInstance::<_, IApplicationDestinations>(
            &ApplicationDestinations,
            None,
            CLSCTX_INPROC_SERVER,
        ) {
            Ok(dests) => {
                if !app_id_ptr.is_null()
                    && let Err(err) = dests.SetAppID(app_id_ptr)
                {
                    log::debug!("IApplicationDestinations::SetAppID failed: {err}");
                }
                if let Err(err) = dests.RemoveAllDestinations() {
                    log::debug!("IApplicationDestinations::RemoveAllDestinations failed: {err}");
                }
            }
            Err(err) => {
                log::debug!("CoCreateInstance(ApplicationDestinations) failed: {err}");
            }
        }

        match CoCreateInstance::<_, ICustomDestinationList>(
            &DestinationList,
            None,
            CLSCTX_INPROC_SERVER,
        ) {
            Ok(list) => {
                if let Err(err) = list.DeleteList(app_id_ptr) {
                    log::debug!("ICustomDestinationList::DeleteList failed: {err}");
                }
            }
            Err(err) => {
                log::debug!("CoCreateInstance(DestinationList) failed: {err}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn clear_os_recent_documents_handles_default_and_mta_threads_without_panicking() {
        // Default test thread (no prior COM apartment or STA).
        super::clear_os_recent_documents();

        // Dedicated MTA thread exercises the `RPC_E_CHANGED_MODE` path without disturbing
        // the existing apartment.
        let handle = std::thread::Builder::new()
            .name("test-mta-jump-list".into())
            .spawn(|| {
                use windows::Win32::System::Com::{
                    COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize,
                };
                let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                super::clear_os_recent_documents();
                if hr.is_ok() {
                    unsafe { CoUninitialize() };
                }
            })
            .expect("spawn MTA test thread");
        handle.join().expect("MTA test thread completed cleanly");
    }
}
