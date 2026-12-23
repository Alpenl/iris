//! Cross-platform OS file-association and default-player integration.
//!
//! - Windows: registers/removes per-user (`HKCU`) ProgID, Capabilities, and
//!   `OpenWithProgids` entries matching `scripts/release/windows-installer.iss`,
//!   notifies Explorer via `SHChangeNotify`, and opens Windows Default Apps
//!   (`ms-settings:defaultapps?registeredAppUser=Iris`, falling back to
//!   `ms-settings:defaultapps`). Never modifies `UserChoice` hashes.
//! - macOS: relies on `CFBundleDocumentTypes` in `Info.plist`; UI presents
//!   native Finder "Get Info -> Open With -> Change All" guidance.

use std::fmt;
use std::path::PathBuf;

use iris_core::locale::UiLocale;

/// Structured error returned by OS file-association registration and settings deep-link helpers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FileAssociationError {
    #[cfg_attr(target_os = "windows", allow(dead_code))]
    FinderManaged,
    #[cfg_attr(target_os = "windows", allow(dead_code))]
    FinderGetInfoOnly,
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    CurrentExeUnavailable(String),
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    InvalidExePathUtf8,
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    InvalidExePathChars,
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    CreateRegKey { subkey: String, error: String },
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    OpenRegKey { subkey: String, error: String },
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    WriteRegValue { subkey: String, error: String },
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    DeleteRegValue {
        subkey: String,
        name: String,
        error: String,
    },
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    DeleteRegTree { subkey: String, error: String },
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    OpenSettingsFailed(usize),
}

impl FileAssociationError {
    pub(crate) fn message(&self, loc: UiLocale) -> String {
        match self {
            Self::FinderManaged => loc
                .pick(
                    "当前平台通过系统访达管理文件关联",
                    "File associations on this platform are managed through Finder",
                )
                .to_owned(),
            Self::FinderGetInfoOnly => loc
                .pick(
                    "当前平台请通过访达「显示简介」设置默认打开方式",
                    "Use Finder \"Get Info\" to change the default app on this platform",
                )
                .to_owned(),
            Self::CurrentExeUnavailable(err) => match loc {
                UiLocale::ZhHans => format!("无法获取当前程序路径：{err}"),
                UiLocale::En => format!("Cannot resolve current executable path: {err}"),
            },
            Self::InvalidExePathUtf8 => loc
                .pick(
                    "当前程序路径包含无效 UTF-8 字符",
                    "Current executable path contains invalid UTF-8",
                )
                .to_owned(),
            Self::InvalidExePathChars => loc
                .pick(
                    "当前程序路径无效，无法写入系统文件关联",
                    "Current executable path contains unsupported characters",
                )
                .to_owned(),
            Self::CreateRegKey { subkey, error } => match loc {
                UiLocale::ZhHans => format!("创建注册表项 {subkey} 失败：{error}"),
                UiLocale::En => format!("Failed to create registry key {subkey}: {error}"),
            },
            Self::OpenRegKey { subkey, error } => match loc {
                UiLocale::ZhHans => format!("打开注册表项 {subkey} 失败：{error}"),
                UiLocale::En => format!("Failed to open registry key {subkey}: {error}"),
            },
            Self::WriteRegValue { subkey, error } => match loc {
                UiLocale::ZhHans => format!("写入注册表项 {subkey} 失败：{error}"),
                UiLocale::En => format!("Failed to write registry key {subkey}: {error}"),
            },
            Self::DeleteRegValue {
                subkey,
                name,
                error,
            } => match loc {
                UiLocale::ZhHans => format!("删除注册表值 {subkey}\\{name} 失败：{error}"),
                UiLocale::En => {
                    format!("Failed to delete registry value {subkey}\\{name}: {error}")
                }
            },
            Self::DeleteRegTree { subkey, error } => match loc {
                UiLocale::ZhHans => format!("删除注册表项 {subkey} 失败：{error}"),
                UiLocale::En => format!("Failed to delete registry key {subkey}: {error}"),
            },
            Self::OpenSettingsFailed(code) => match loc {
                UiLocale::ZhHans => format!("无法启动系统设置（错误码 {code}）"),
                UiLocale::En => format!("Failed to open system settings (error code {code})"),
            },
        }
    }
}

impl fmt::Display for FileAssociationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message(UiLocale::En))
    }
}

/// Platform capability for OS file-association management.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileAssociationSupport {
    /// Windows per-user (`HKCU`) registry registration and Default Apps deep link.
    Windows,
    /// macOS `Info.plist` declarations managed through Finder.
    MacOs,
}

/// Current per-user (`HKCU`) file-association registration state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FileAssociationStatus {
    /// Registered in `HKCU` and pointing to the currently running executable.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    Registered,
    /// Registered in `HKCU`, but pointing to a different executable path.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    RegisteredOtherPath(PathBuf),
    /// Not registered (or incomplete registration).
    NotRegistered,
}

pub(crate) fn file_association_support() -> FileAssociationSupport {
    if cfg!(target_os = "windows") {
        FileAssociationSupport::Windows
    } else {
        FileAssociationSupport::MacOs
    }
}

pub(crate) fn file_association_status() -> FileAssociationStatus {
    #[cfg(target_os = "windows")]
    {
        win32::query_status()
    }
    #[cfg(not(target_os = "windows"))]
    {
        FileAssociationStatus::NotRegistered
    }
}

pub(crate) fn register_file_associations() -> Result<(), FileAssociationError> {
    #[cfg(target_os = "windows")]
    {
        win32::register()
    }
    #[cfg(not(target_os = "windows"))]
    {
        Err(FileAssociationError::FinderManaged)
    }
}

pub(crate) fn unregister_file_associations() -> Result<(), FileAssociationError> {
    #[cfg(target_os = "windows")]
    {
        win32::unregister()
    }
    #[cfg(not(target_os = "windows"))]
    {
        Err(FileAssociationError::FinderManaged)
    }
}

pub(crate) fn open_default_apps_settings() -> Result<(), FileAssociationError> {
    #[cfg(target_os = "windows")]
    {
        win32::open_default_apps_settings()
    }
    #[cfg(not(target_os = "windows"))]
    {
        Err(FileAssociationError::FinderGetInfoOnly)
    }
}

#[cfg(target_os = "windows")]
pub(super) use spec::strip_verbatim_prefix;

/// Pure Windows registry schema, path normalization, and status classification
/// compiled on Windows and in cross-platform unit tests.
#[cfg(any(target_os = "windows", test))]
mod spec {
    use std::borrow::Cow;
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};

    use super::{FileAssociationError, FileAssociationStatus};

    pub(super) const PROGID: &str = "Iris.Media";
    pub(super) const PROGID_KEY: &str = r"Software\Classes\Iris.Media";
    pub(super) const PROGID_ICON_KEY: &str = r"Software\Classes\Iris.Media\DefaultIcon";
    pub(super) const PROGID_COMMAND_KEY: &str = r"Software\Classes\Iris.Media\shell\open\command";
    pub(super) const REGISTERED_APPS_KEY: &str = r"Software\RegisteredApplications";
    pub(super) const REGISTERED_APP_NAME: &str = "Iris";
    pub(super) const APP_ROOT_KEY: &str = r"Software\Iris";
    pub(super) const CAPABILITIES_KEY: &str = r"Software\Iris\Capabilities";
    pub(super) const FILE_ASSOC_KEY: &str = r"Software\Iris\Capabilities\FileAssociations";
    pub(super) const PROGID_FRIENDLY_NAME: &str = "Iris media";
    pub(super) const APP_NAME: &str = "Iris";
    pub(super) const APP_DESCRIPTION: &str = "Iris media player";
    pub(super) const DEFAULT_APPS_APP_URI: &str = "ms-settings:defaultapps?registeredAppUser=Iris";
    pub(super) const DEFAULT_APPS_FALLBACK_URI: &str = "ms-settings:defaultapps";

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(super) struct RegistryValueSpec {
        pub(super) subkey: String,
        /// `None` writes the key's `(Default)` value.
        pub(super) name: Option<String>,
        pub(super) data: String,
    }

    pub(in crate::platform) fn strip_verbatim_prefix(raw: &str) -> Cow<'_, str> {
        if raw.len() >= 8 && raw.as_bytes()[..8].eq_ignore_ascii_case(br"\\?\UNC\") {
            return Cow::Owned(format!(r"\\{}", &raw[8..]));
        }
        if let Some(rest) = raw.strip_prefix(r"\\?\") {
            let bytes = rest.as_bytes();
            if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
                return Cow::Borrowed(rest);
            }
        }
        Cow::Borrowed(raw)
    }

    pub(super) fn normalize_exe_path(path: &Path) -> Result<String, FileAssociationError> {
        let raw = path
            .to_str()
            .ok_or(FileAssociationError::InvalidExePathUtf8)?;
        let stripped = strip_verbatim_prefix(raw);
        let trimmed = stripped.trim();
        if trimmed.is_empty()
            || trimmed.contains('"')
            || trimmed.contains('\0')
            || trimmed.contains('\r')
            || trimmed.contains('\n')
        {
            return Err(FileAssociationError::InvalidExePathChars);
        }
        Ok(trimmed.to_string())
    }

    pub(super) fn format_open_command(exe: &str) -> String {
        format!("\"{exe}\" \"%1\"")
    }

    pub(super) fn format_icon_location(exe: &str) -> String {
        format!("{exe},0")
    }

    /// Builds the exact `HKCU` registry entries matching `scripts/release/windows-installer.iss`.
    pub(super) fn build_registration_entries(
        exe_path: &Path,
    ) -> Result<Vec<RegistryValueSpec>, FileAssociationError> {
        let exe = normalize_exe_path(exe_path)?;
        let icon = format_icon_location(&exe);
        let command = format_open_command(&exe);
        let mut entries = vec![
            RegistryValueSpec {
                subkey: PROGID_KEY.into(),
                name: None,
                data: PROGID_FRIENDLY_NAME.into(),
            },
            RegistryValueSpec {
                subkey: PROGID_ICON_KEY.into(),
                name: None,
                data: icon.clone(),
            },
            RegistryValueSpec {
                subkey: PROGID_COMMAND_KEY.into(),
                name: None,
                data: command,
            },
            RegistryValueSpec {
                subkey: REGISTERED_APPS_KEY.into(),
                name: Some(REGISTERED_APP_NAME.into()),
                data: CAPABILITIES_KEY.into(),
            },
            RegistryValueSpec {
                subkey: CAPABILITIES_KEY.into(),
                name: Some("ApplicationName".into()),
                data: APP_NAME.into(),
            },
            RegistryValueSpec {
                subkey: CAPABILITIES_KEY.into(),
                name: Some("ApplicationDescription".into()),
                data: APP_DESCRIPTION.into(),
            },
            RegistryValueSpec {
                subkey: CAPABILITIES_KEY.into(),
                name: Some("ApplicationIcon".into()),
                data: icon,
            },
        ];
        for ext in iris_core::library::media_extensions() {
            entries.push(RegistryValueSpec {
                subkey: format!(r"Software\Classes\.{ext}\OpenWithProgids"),
                name: Some(PROGID.into()),
                data: String::new(),
            });
            entries.push(RegistryValueSpec {
                subkey: FILE_ASSOC_KEY.into(),
                name: Some(format!(".{ext}")),
                data: PROGID.into(),
            });
        }
        Ok(entries)
    }

    pub(super) fn parse_command_exe(command: &str) -> Option<&str> {
        let trimmed = command.trim_start();
        if let Some(rest) = trimmed.strip_prefix('"') {
            let end = rest.find('"')?;
            let exe = &rest[..end];
            (!exe.is_empty()).then_some(exe)
        } else {
            let exe = trimmed.split_whitespace().next()?;
            (!exe.is_empty()).then_some(exe)
        }
    }

    fn canonical_windows_path_key(raw: &str) -> String {
        strip_verbatim_prefix(raw.trim())
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_lowercase()
    }

    pub(super) fn paths_match_windows(a: &str, b: &str) -> bool {
        let ca = canonical_windows_path_key(a);
        let cb = canonical_windows_path_key(b);
        !ca.is_empty() && ca == cb
    }

    pub(super) fn classify_registration(
        registered_app: Option<&str>,
        has_capabilities: bool,
        open_command: Option<&str>,
        current_exe: &Path,
    ) -> FileAssociationStatus {
        let app_ok =
            registered_app.is_some_and(|v| v.trim().eq_ignore_ascii_case(CAPABILITIES_KEY));
        if !app_ok || !has_capabilities {
            return FileAssociationStatus::NotRegistered;
        }
        let Some(cmd_exe) = open_command.and_then(parse_command_exe) else {
            return FileAssociationStatus::NotRegistered;
        };
        if normalize_exe_path(current_exe).is_ok_and(|cur| paths_match_windows(cmd_exe, &cur)) {
            FileAssociationStatus::Registered
        } else {
            FileAssociationStatus::RegisteredOtherPath(PathBuf::from(
                strip_verbatim_prefix(cmd_exe).as_ref(),
            ))
        }
    }

    fn is_safe_dot_extension(dot_ext: &str) -> bool {
        let Some(ext) = dot_ext.strip_prefix('.') else {
            return false;
        };
        (1..=16).contains(&ext.len()) && ext.bytes().all(|b| b.is_ascii_alphanumeric())
    }

    /// Returns `(open_with_subkey, ext_subkey)` pairs to prune during unregistration.
    pub(super) fn open_with_cleanup_keys(extra_dot_exts: &[String]) -> Vec<(String, String)> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        let mut push_ext = |ext: &str| {
            let lower = ext.to_ascii_lowercase();
            if seen.insert(lower.clone()) {
                out.push((
                    format!(r"Software\Classes\.{lower}\OpenWithProgids"),
                    format!(r"Software\Classes\.{lower}"),
                ));
            }
        };
        for ext in iris_core::library::media_extensions() {
            push_ext(ext);
        }
        for dot_ext in extra_dot_exts {
            if is_safe_dot_extension(dot_ext) {
                push_ext(&dot_ext[1..]);
            }
        }
        out
    }

    pub(super) fn encode_reg_sz_bytes(value: &str) -> Vec<u8> {
        let mut out = Vec::with_capacity((value.len() + 1) * 2);
        for unit in value.encode_utf16().chain(std::iter::once(0u16)) {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        out
    }

    pub(super) fn decode_reg_sz_bytes(bytes: &[u8]) -> Option<String> {
        let (chunks, remainder) = bytes.as_chunks::<2>();
        if !remainder.is_empty() {
            return None;
        }
        let mut units: Vec<u16> = chunks.iter().copied().map(u16::from_le_bytes).collect();
        while units.last() == Some(&0) {
            units.pop();
        }
        String::from_utf16(&units).ok()
    }
}

#[cfg(target_os = "windows")]
mod win32 {
    use std::path::Path;

    use windows::Win32::Foundation::{
        ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, ERROR_PATH_NOT_FOUND,
        ERROR_SUCCESS, WIN32_ERROR,
    };
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, KEY_WRITE, REG_OPTION_NON_VOLATILE,
        REG_SAM_FLAGS, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW, RegDeleteKeyW,
        RegDeleteTreeW, RegDeleteValueW, RegEnumValueW, RegOpenKeyExW, RegQueryInfoKeyW,
        RegQueryValueExW, RegSetValueExW,
    };
    use windows::Win32::UI::Shell::{
        SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify, ShellExecuteW,
    };
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{PCWSTR, PWSTR};

    use super::spec::{
        APP_ROOT_KEY, CAPABILITIES_KEY, DEFAULT_APPS_APP_URI, DEFAULT_APPS_FALLBACK_URI,
        FILE_ASSOC_KEY, PROGID, PROGID_COMMAND_KEY, PROGID_KEY, REGISTERED_APP_NAME,
        REGISTERED_APPS_KEY, build_registration_entries, classify_registration,
        decode_reg_sz_bytes, encode_reg_sz_bytes, open_with_cleanup_keys,
    };
    use super::{FileAssociationError, FileAssociationStatus};

    struct RegKey(HKEY);

    impl Drop for RegKey {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: `self.0` was obtained from `RegCreateKeyExW` or `RegOpenKeyExW`.
                unsafe {
                    let _ = RegCloseKey(self.0);
                }
            }
        }
    }

    fn encode_wide_nul(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0u16)).collect()
    }

    fn is_not_found(code: WIN32_ERROR) -> bool {
        code == ERROR_FILE_NOT_FOUND || code == ERROR_PATH_NOT_FOUND
    }

    fn win32_error_string(code: WIN32_ERROR) -> String {
        std::io::Error::from_raw_os_error(code.0 as i32).to_string()
    }

    fn create_reg_key(
        root: HKEY,
        subkey: &str,
        sam: REG_SAM_FLAGS,
    ) -> Result<RegKey, FileAssociationError> {
        let subkey_w = encode_wide_nul(subkey);
        let mut handle = HKEY::default();
        // SAFETY: `subkey_w` is NUL-terminated UTF-16 and `handle` is a valid out-pointer.
        let code = unsafe {
            RegCreateKeyExW(
                root,
                PCWSTR(subkey_w.as_ptr()),
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                sam,
                None,
                &mut handle,
                None,
            )
        };
        if code != ERROR_SUCCESS {
            return Err(FileAssociationError::CreateRegKey {
                subkey: subkey.to_owned(),
                error: win32_error_string(code),
            });
        }
        Ok(RegKey(handle))
    }

    fn open_reg_key(
        root: HKEY,
        subkey: &str,
        sam: REG_SAM_FLAGS,
    ) -> Result<Option<RegKey>, FileAssociationError> {
        let subkey_w = encode_wide_nul(subkey);
        let mut handle = HKEY::default();
        // SAFETY: `subkey_w` is NUL-terminated UTF-16 and `handle` is a valid out-pointer.
        let code =
            unsafe { RegOpenKeyExW(root, PCWSTR(subkey_w.as_ptr()), None, sam, &mut handle) };
        if is_not_found(code) {
            return Ok(None);
        }
        if code != ERROR_SUCCESS {
            return Err(FileAssociationError::OpenRegKey {
                subkey: subkey.to_owned(),
                error: win32_error_string(code),
            });
        }
        Ok(Some(RegKey(handle)))
    }

    fn write_reg_sz(
        root: HKEY,
        subkey: &str,
        name: Option<&str>,
        value: &str,
    ) -> Result<(), FileAssociationError> {
        let key = create_reg_key(root, subkey, KEY_WRITE)?;
        let name_w = name.map(encode_wide_nul);
        let name_ptr = name_w
            .as_ref()
            .map_or(PCWSTR::null(), |buf| PCWSTR(buf.as_ptr()));
        let bytes = encode_reg_sz_bytes(value);
        // SAFETY: `key.0` is valid, `name_ptr` is either null or NUL-terminated UTF-16,
        // and `bytes` is a NUL-terminated UTF-16LE byte slice.
        let code = unsafe { RegSetValueExW(key.0, name_ptr, None, REG_SZ, Some(bytes.as_slice())) };
        if code != ERROR_SUCCESS {
            return Err(FileAssociationError::WriteRegValue {
                subkey: subkey.to_owned(),
                error: win32_error_string(code),
            });
        }
        Ok(())
    }

    fn read_reg_sz(root: HKEY, subkey: &str, name: Option<&str>) -> Option<String> {
        const MAX_BYTES: u32 = 64 * 1024;
        let key = open_reg_key(root, subkey, KEY_READ).ok()??;
        let name_w = name.map(encode_wide_nul);
        let name_ptr = name_w
            .as_ref()
            .map_or(PCWSTR::null(), |buf| PCWSTR(buf.as_ptr()));
        let mut value_type = REG_VALUE_TYPE::default();
        let mut byte_len: u32 = 0;
        // SAFETY: Querying required buffer size without writing to data pointer.
        let code = unsafe {
            RegQueryValueExW(
                key.0,
                name_ptr,
                None,
                Some(&mut value_type),
                None,
                Some(&mut byte_len),
            )
        };
        if code != ERROR_SUCCESS || value_type != REG_SZ || byte_len > MAX_BYTES {
            return None;
        }
        if byte_len == 0 {
            return Some(String::new());
        }
        for _ in 0..4 {
            let mut buf = vec![0u8; byte_len as usize];
            let mut read_len = byte_len;
            // SAFETY: `buf` has at least `read_len` writable bytes.
            let code = unsafe {
                RegQueryValueExW(
                    key.0,
                    name_ptr,
                    None,
                    Some(&mut value_type),
                    Some(buf.as_mut_ptr()),
                    Some(&mut read_len),
                )
            };
            if code == ERROR_SUCCESS {
                if value_type != REG_SZ {
                    return None;
                }
                buf.truncate((read_len as usize).min(buf.len()));
                return decode_reg_sz_bytes(&buf);
            }
            if code == ERROR_MORE_DATA && read_len <= MAX_BYTES {
                byte_len = read_len;
                continue;
            }
            return None;
        }
        None
    }

    fn enum_value_names(root: HKEY, subkey: &str) -> Vec<String> {
        let Ok(Some(key)) = open_reg_key(root, subkey, KEY_READ) else {
            return Vec::new();
        };
        let mut names = Vec::new();
        let mut index: u32 = 0;
        let mut buf = vec![0u16; 64];
        loop {
            let mut char_len = buf.len() as u32;
            // SAFETY: `buf` holds `char_len` writable UTF-16 code units.
            let code = unsafe {
                RegEnumValueW(
                    key.0,
                    index,
                    Some(PWSTR(buf.as_mut_ptr())),
                    &mut char_len,
                    None,
                    None,
                    None,
                    None,
                )
            };
            if code == ERROR_NO_MORE_ITEMS {
                break;
            }
            if code == ERROR_MORE_DATA {
                if buf.len() < 512 {
                    buf.resize(buf.len() * 2, 0);
                    continue;
                }
                index = index.saturating_add(1);
                continue;
            }
            if code != ERROR_SUCCESS {
                break;
            }
            if let Ok(name) = String::from_utf16(&buf[..(char_len as usize).min(buf.len())]) {
                names.push(name);
            }
            index = index.saturating_add(1);
            if index >= 1024 {
                break;
            }
        }
        names
    }

    fn delete_value_if_present(
        root: HKEY,
        subkey: &str,
        name: &str,
    ) -> Result<(), FileAssociationError> {
        let Some(key) = open_reg_key(root, subkey, KEY_SET_VALUE)? else {
            return Ok(());
        };
        let name_w = encode_wide_nul(name);
        // SAFETY: `key.0` is valid and `name_w` is NUL-terminated UTF-16.
        let code = unsafe { RegDeleteValueW(key.0, PCWSTR(name_w.as_ptr())) };
        if is_not_found(code) || code == ERROR_SUCCESS {
            return Ok(());
        }
        Err(FileAssociationError::DeleteRegValue {
            subkey: subkey.to_owned(),
            name: name.to_owned(),
            error: win32_error_string(code),
        })
    }

    fn delete_tree_if_present(root: HKEY, subkey: &str) -> Result<(), FileAssociationError> {
        let subkey_w = encode_wide_nul(subkey);
        // SAFETY: `subkey_w` is NUL-terminated UTF-16.
        let code = unsafe { RegDeleteTreeW(root, PCWSTR(subkey_w.as_ptr())) };
        if is_not_found(code) || code == ERROR_SUCCESS {
            return Ok(());
        }
        Err(FileAssociationError::DeleteRegTree {
            subkey: subkey.to_owned(),
            error: win32_error_string(code),
        })
    }

    /// Removes `subkey` only when it has zero subkeys and zero values (never touching shared keys).
    fn delete_key_if_empty(root: HKEY, subkey: &str) {
        let Ok(Some(key)) = open_reg_key(root, subkey, KEY_READ) else {
            return;
        };
        let mut subkeys: u32 = 0;
        let mut values: u32 = 0;
        // SAFETY: `key.0` is valid and both out-pointers are valid `u32` references.
        let info_code = unsafe {
            RegQueryInfoKeyW(
                key.0,
                None,
                None,
                None,
                Some(&mut subkeys),
                None,
                None,
                Some(&mut values),
                None,
                None,
                None,
                None,
            )
        };
        drop(key);
        if info_code != ERROR_SUCCESS || subkeys != 0 || values != 0 {
            return;
        }
        let subkey_w = encode_wide_nul(subkey);
        // SAFETY: `subkey_w` is NUL-terminated UTF-16; the `RegQueryInfoKeyW` check above verified
        // zero subkeys and zero values, and `RegDeleteKeyW` also rejects keys that gained subkeys.
        let del_code = unsafe { RegDeleteKeyW(root, PCWSTR(subkey_w.as_ptr())) };
        if del_code != ERROR_SUCCESS && !is_not_found(del_code) {
            log::debug!(
                "Skipping non-empty or busy registry key `{subkey}`: code {}",
                del_code.0
            );
        }
    }

    pub(super) fn register_under_root(
        root: HKEY,
        exe_path: &Path,
    ) -> Result<(), FileAssociationError> {
        for spec in build_registration_entries(exe_path)? {
            write_reg_sz(root, &spec.subkey, spec.name.as_deref(), &spec.data)?;
        }
        Ok(())
    }

    pub(super) fn unregister_under_root(root: HKEY) -> Result<(), FileAssociationError> {
        let extra_dot_exts = enum_value_names(root, FILE_ASSOC_KEY);
        delete_value_if_present(root, REGISTERED_APPS_KEY, REGISTERED_APP_NAME)?;
        delete_tree_if_present(root, CAPABILITIES_KEY)?;
        delete_key_if_empty(root, APP_ROOT_KEY);
        delete_tree_if_present(root, PROGID_KEY)?;
        for (open_with_key, ext_key) in open_with_cleanup_keys(&extra_dot_exts) {
            delete_value_if_present(root, &open_with_key, PROGID)?;
            delete_key_if_empty(root, &open_with_key);
            delete_key_if_empty(root, &ext_key);
        }
        Ok(())
    }

    pub(super) fn status_under_root(root: HKEY, current_exe: &Path) -> FileAssociationStatus {
        let registered_app = read_reg_sz(root, REGISTERED_APPS_KEY, Some(REGISTERED_APP_NAME));
        let has_capabilities = read_reg_sz(root, CAPABILITIES_KEY, Some("ApplicationName"))
            .is_some_and(|v| !v.trim().is_empty());
        let open_command = read_reg_sz(root, PROGID_COMMAND_KEY, None);
        classify_registration(
            registered_app.as_deref(),
            has_capabilities,
            open_command.as_deref(),
            current_exe,
        )
    }

    fn notify_associations_changed() {
        // SAFETY: Standard Win32 shell notification with null item pointers.
        unsafe {
            SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
        }
    }

    pub(super) fn query_status() -> FileAssociationStatus {
        let Ok(exe) = std::env::current_exe() else {
            return FileAssociationStatus::NotRegistered;
        };
        status_under_root(HKEY_CURRENT_USER, &exe)
    }

    pub(super) fn register() -> Result<(), FileAssociationError> {
        let exe = std::env::current_exe()
            .map_err(|e| FileAssociationError::CurrentExeUnavailable(e.to_string()))?;
        register_under_root(HKEY_CURRENT_USER, &exe)?;
        notify_associations_changed();
        Ok(())
    }

    pub(super) fn unregister() -> Result<(), FileAssociationError> {
        unregister_under_root(HKEY_CURRENT_USER)?;
        notify_associations_changed();
        Ok(())
    }

    fn open_shell_uri(uri: &str) -> Result<(), FileAssociationError> {
        let op = encode_wide_nul("open");
        let target = encode_wide_nul(uri);
        // SAFETY: `op` and `target` are NUL-terminated UTF-16 buffers outliving the call.
        let handle = unsafe {
            ShellExecuteW(
                None,
                PCWSTR(op.as_ptr()),
                PCWSTR(target.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        let code = handle.0.addr();
        if code > 32 {
            Ok(())
        } else {
            Err(FileAssociationError::OpenSettingsFailed(code))
        }
    }

    pub(super) fn open_default_apps_settings() -> Result<(), FileAssociationError> {
        open_shell_uri(DEFAULT_APPS_APP_URI).or_else(|first_err| {
            log::warn!(
                "Opening `{DEFAULT_APPS_APP_URI}` failed ({first_err}); falling back to `{DEFAULT_APPS_FALLBACK_URI}`"
            );
            open_shell_uri(DEFAULT_APPS_FALLBACK_URI)
        })
    }

    #[cfg(test)]
    mod tests {
        use std::path::Path;
        use std::time::{SystemTime, UNIX_EPOCH};

        use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, KEY_ALL_ACCESS, KEY_READ};

        use super::super::spec::{
            APP_ROOT_KEY, CAPABILITIES_KEY, FILE_ASSOC_KEY, PROGID, PROGID_COMMAND_KEY,
            PROGID_ICON_KEY, PROGID_KEY, REGISTERED_APP_NAME, REGISTERED_APPS_KEY,
        };
        use super::{
            FileAssociationStatus, RegKey, create_reg_key, delete_key_if_empty,
            delete_tree_if_present, open_reg_key, read_reg_sz, register_under_root,
            status_under_root, unregister_under_root, write_reg_sz,
        };

        struct TempRegRoot {
            subkey: String,
            key: Option<RegKey>,
        }

        impl TempRegRoot {
            fn new() -> Self {
                let nanos = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| d.as_nanos());
                let subkey = format!(
                    r"Software\Iris\__test_file_assoc_{}_{}",
                    std::process::id(),
                    nanos
                );
                let key = create_reg_key(HKEY_CURRENT_USER, &subkey, KEY_ALL_ACCESS)
                    .expect("create test reg root");
                Self {
                    subkey,
                    key: Some(key),
                }
            }

            fn handle(&self) -> HKEY {
                self.key.as_ref().expect("active test reg root").0
            }
        }

        impl Drop for TempRegRoot {
            fn drop(&mut self) {
                self.key.take();
                let _ = delete_tree_if_present(HKEY_CURRENT_USER, &self.subkey);
                delete_key_if_empty(HKEY_CURRENT_USER, APP_ROOT_KEY);
            }
        }

        #[test]
        fn hkcu_register_status_and_unregister_preserve_foreign_entries() {
            let root = TempRegRoot::new();
            let hkey = root.handle();
            let exe = Path::new(r"C:\Users\Alice\Portable Iris\iris.exe");
            let other = Path::new(r"D:\Other\iris.exe");

            // Seed unrelated foreign entries on shared extension keys.
            write_reg_sz(
                hkey,
                r"Software\Classes\.mkv\OpenWithProgids",
                Some("Other.MKV"),
                "",
            )
            .unwrap();
            write_reg_sz(hkey, r"Software\Classes\.mp4", None, "Other.MP4").unwrap();

            assert_eq!(
                status_under_root(hkey, exe),
                FileAssociationStatus::NotRegistered
            );

            register_under_root(hkey, exe).expect("register");
            assert_eq!(
                status_under_root(hkey, exe),
                FileAssociationStatus::Registered
            );
            assert_eq!(
                status_under_root(
                    hkey,
                    Path::new(r"\\?\c:\users\alice\portable iris\iris.exe")
                ),
                FileAssociationStatus::Registered
            );
            assert_eq!(
                status_under_root(hkey, other),
                FileAssociationStatus::RegisteredOtherPath(exe.to_path_buf())
            );
            assert_eq!(
                read_reg_sz(hkey, REGISTERED_APPS_KEY, Some(REGISTERED_APP_NAME)).as_deref(),
                Some(CAPABILITIES_KEY)
            );
            assert_eq!(
                read_reg_sz(hkey, PROGID_COMMAND_KEY, None).as_deref(),
                Some(r#""C:\Users\Alice\Portable Iris\iris.exe" "%1""#)
            );
            assert_eq!(
                read_reg_sz(hkey, PROGID_ICON_KEY, None).as_deref(),
                Some(r"C:\Users\Alice\Portable Iris\iris.exe,0")
            );
            for ext in iris_core::library::media_extensions() {
                assert_eq!(
                    read_reg_sz(hkey, FILE_ASSOC_KEY, Some(&format!(".{ext}"))).as_deref(),
                    Some(PROGID)
                );
                assert_eq!(
                    read_reg_sz(
                        hkey,
                        &format!(r"Software\Classes\.{ext}\OpenWithProgids"),
                        Some(PROGID)
                    )
                    .as_deref(),
                    Some("")
                );
            }

            unregister_under_root(hkey).expect("unregister");
            assert_eq!(
                status_under_root(hkey, exe),
                FileAssociationStatus::NotRegistered
            );
            assert!(read_reg_sz(hkey, REGISTERED_APPS_KEY, Some(REGISTERED_APP_NAME)).is_none());
            assert!(read_reg_sz(hkey, PROGID_KEY, None).is_none());
            assert!(read_reg_sz(hkey, CAPABILITIES_KEY, Some("ApplicationName")).is_none());
            assert!(
                open_reg_key(hkey, APP_ROOT_KEY, KEY_READ)
                    .unwrap()
                    .is_none()
            );
            assert!(
                open_reg_key(hkey, r"Software\Classes\.flac", KEY_READ)
                    .unwrap()
                    .is_none()
            );
            // Foreign keys and values must remain completely intact.
            assert_eq!(
                read_reg_sz(
                    hkey,
                    r"Software\Classes\.mkv\OpenWithProgids",
                    Some("Other.MKV")
                )
                .as_deref(),
                Some("")
            );
            assert_eq!(
                read_reg_sz(hkey, r"Software\Classes\.mp4", None).as_deref(),
                Some("Other.MP4")
            );
            assert!(
                read_reg_sz(hkey, r"Software\Classes\.mkv\OpenWithProgids", Some(PROGID)).is_none()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::spec::{
        APP_DESCRIPTION, APP_NAME, APP_ROOT_KEY, CAPABILITIES_KEY, DEFAULT_APPS_APP_URI,
        DEFAULT_APPS_FALLBACK_URI, FILE_ASSOC_KEY, PROGID, PROGID_COMMAND_KEY,
        PROGID_FRIENDLY_NAME, PROGID_ICON_KEY, PROGID_KEY, REGISTERED_APP_NAME,
        REGISTERED_APPS_KEY, RegistryValueSpec, build_registration_entries, classify_registration,
        decode_reg_sz_bytes, encode_reg_sz_bytes, format_icon_location, format_open_command,
        normalize_exe_path, open_with_cleanup_keys, parse_command_exe, paths_match_windows,
        strip_verbatim_prefix,
    };
    use super::{FileAssociationError, FileAssociationStatus};

    #[test]
    fn registry_plan_matches_windows_installer_schema_and_all_media_extensions() {
        let exe = Path::new(r"\\?\C:\Users\Alice\AppData\Local\Programs\Iris\iris.exe");
        let entries = build_registration_entries(exe).expect("valid exe path");
        let exts: Vec<&str> = iris_core::library::media_extensions().collect();
        assert_eq!(entries.len(), 7 + exts.len() * 2);

        let expected_exe = r"C:\Users\Alice\AppData\Local\Programs\Iris\iris.exe";
        let find = |subkey: &str, name: Option<&str>| -> Option<&str> {
            entries
                .iter()
                .find(|e| e.subkey == subkey && e.name.as_deref() == name)
                .map(|e| e.data.as_str())
        };

        assert_eq!(find(PROGID_KEY, None), Some(PROGID_FRIENDLY_NAME));
        assert_eq!(
            find(PROGID_ICON_KEY, None),
            Some(format_icon_location(expected_exe).as_str())
        );
        assert_eq!(
            find(PROGID_COMMAND_KEY, None),
            Some(format_open_command(expected_exe).as_str())
        );
        assert_eq!(
            find(REGISTERED_APPS_KEY, Some(REGISTERED_APP_NAME)),
            Some(CAPABILITIES_KEY)
        );
        assert_eq!(
            find(CAPABILITIES_KEY, Some("ApplicationName")),
            Some(APP_NAME)
        );
        assert_eq!(
            find(CAPABILITIES_KEY, Some("ApplicationDescription")),
            Some(APP_DESCRIPTION)
        );
        assert_eq!(
            find(CAPABILITIES_KEY, Some("ApplicationIcon")),
            Some(format_icon_location(expected_exe).as_str())
        );
        assert_eq!(APP_ROOT_KEY, r"Software\Iris");
        assert_eq!(
            DEFAULT_APPS_APP_URI,
            "ms-settings:defaultapps?registeredAppUser=Iris"
        );
        assert_eq!(DEFAULT_APPS_FALLBACK_URI, "ms-settings:defaultapps");

        for ext in &exts {
            assert_eq!(
                find(
                    &format!(r"Software\Classes\.{ext}\OpenWithProgids"),
                    Some(PROGID)
                ),
                Some("")
            );
            assert_eq!(find(FILE_ASSOC_KEY, Some(&format!(".{ext}"))), Some(PROGID));
        }

        // Verify exact spec struct fields for spaces and Unicode paths.
        let unicode_exe = Path::new(r"D:\便携软件\Iris Player\iris.exe");
        let unicode_entries = build_registration_entries(unicode_exe).unwrap();
        assert!(unicode_entries.contains(&RegistryValueSpec {
            subkey: PROGID_COMMAND_KEY.into(),
            name: None,
            data: r#""D:\便携软件\Iris Player\iris.exe" "%1""#.into(),
        }));
    }

    #[test]
    fn registration_never_suppresses_explorer_video_thumbnails() {
        let exe = Path::new(r"C:\Users\Alice\AppData\Local\Programs\Iris\iris.exe");
        let entries = build_registration_entries(exe).expect("valid exe path");

        // Windows Explorer loads video thumbnails via HKCR\.<ext>\ShellEx\{e357fccd-...}
        // and SystemFileAssociations\video. Iris.Media must never overwrite extension
        // default ProgIDs, ShellEx handlers, PerceivedType, or Treatment values.
        for entry in &entries {
            let subkey_lower = entry.subkey.to_ascii_lowercase();
            assert!(
                !subkey_lower.contains("shellex"),
                "must not register ShellEx overrides: {entry:?}"
            );
            if let Some(name) = entry.name.as_deref() {
                let name_lower = name.to_ascii_lowercase();
                assert!(
                    name_lower != "perceivedtype" && name_lower != "treatment",
                    "must not override PerceivedType/Treatment: {entry:?}"
                );
            }
            if subkey_lower.starts_with(r"software\classes\.") {
                assert!(
                    subkey_lower.ends_with(r"\openwithprogids"),
                    "extension registration must stay scoped to OpenWithProgids: {entry:?}"
                );
            }
        }
    }

    #[test]
    fn exe_path_normalization_strips_verbatim_prefixes_and_rejects_unsafe_chars() {
        assert_eq!(
            strip_verbatim_prefix(r"\\?\C:\Iris\iris.exe").as_ref(),
            r"C:\Iris\iris.exe"
        );
        assert_eq!(
            strip_verbatim_prefix(r"\\?\UNC\nas\apps\iris.exe").as_ref(),
            r"\\nas\apps\iris.exe"
        );
        assert_eq!(
            strip_verbatim_prefix(r"\\?\unc\nas\apps\iris.exe").as_ref(),
            r"\\nas\apps\iris.exe"
        );
        assert_eq!(
            normalize_exe_path(Path::new(r"\\?\D:\Apps\Iris\iris.exe")).unwrap(),
            r"D:\Apps\Iris\iris.exe"
        );
        for bad in [
            "",
            "   ",
            r#"C:\bad"quote\iris.exe"#,
            "C:\\bad\0nul\\iris.exe",
            "C:\\bad\nnewline\\iris.exe",
        ] {
            assert!(
                normalize_exe_path(Path::new(bad)).is_err(),
                "expected error for {bad:?}"
            );
        }
    }

    #[test]
    fn command_parsing_and_status_classification_cover_all_states() {
        let cur = Path::new(r"C:\Program Files\Iris\iris.exe");
        assert_eq!(
            parse_command_exe(r#""C:\Program Files\Iris\iris.exe" "%1""#),
            Some(r"C:\Program Files\Iris\iris.exe")
        );
        assert_eq!(
            parse_command_exe(r"C:\Iris\iris.exe %1"),
            Some(r"C:\Iris\iris.exe")
        );
        assert_eq!(parse_command_exe(r#""""#), None);
        assert_eq!(parse_command_exe("   "), None);

        assert!(paths_match_windows(
            r"\\?\C:\Program Files\Iris\iris.exe",
            r"c:/program files/iris/iris.exe"
        ));
        assert!(!paths_match_windows(
            r"C:\Iris\iris.exe",
            r"D:\Iris\iris.exe"
        ));

        // Registered for current exe (case-insensitive + verbatim tolerant).
        assert_eq!(
            classify_registration(
                Some(r"software\iris\capabilities"),
                true,
                Some(r#""c:\program files\iris\iris.exe" "%1""#),
                cur,
            ),
            FileAssociationStatus::Registered
        );

        // Registered to another path.
        assert_eq!(
            classify_registration(
                Some(CAPABILITIES_KEY),
                true,
                Some(r#""D:\Portable\Iris\iris.exe" "%1""#),
                cur,
            ),
            FileAssociationStatus::RegisteredOtherPath(PathBuf::from(r"D:\Portable\Iris\iris.exe"))
        );

        // Missing RegisteredApplications or Capabilities or command -> NotRegistered.
        assert_eq!(
            classify_registration(
                None,
                true,
                Some(r#""C:\Program Files\Iris\iris.exe" "%1""#),
                cur
            ),
            FileAssociationStatus::NotRegistered
        );
        assert_eq!(
            classify_registration(
                Some(CAPABILITIES_KEY),
                false,
                Some(r#""C:\Program Files\Iris\iris.exe" "%1""#),
                cur,
            ),
            FileAssociationStatus::NotRegistered
        );
        assert_eq!(
            classify_registration(Some(CAPABILITIES_KEY), true, None, cur),
            FileAssociationStatus::NotRegistered
        );
        assert_eq!(
            classify_registration(
                Some(r"Software\OtherApp\Capabilities"),
                true,
                Some(r#""C:\Program Files\Iris\iris.exe" "%1""#),
                cur,
            ),
            FileAssociationStatus::NotRegistered
        );
    }

    #[test]
    fn open_with_cleanup_keys_dedupes_and_filters_unsafe_registry_names() {
        let extras = vec![
            ".MKV".to_string(),
            ".ogv".to_string(),
            r"..\evil".to_string(),
            ".bad\\path".to_string(),
            "nodot".to_string(),
            ".".to_string(),
        ];
        let keys = open_with_cleanup_keys(&extras);
        let canonical_count = iris_core::library::media_extensions().count();
        // Only `.ogv` is a new valid extension; `.MKV` dedupes against `mkv`, invalid ones are rejected.
        assert_eq!(keys.len(), canonical_count + 1);
        assert!(keys.contains(&(
            r"Software\Classes\.ogv\OpenWithProgids".into(),
            r"Software\Classes\.ogv".into()
        )));
        assert!(
            !keys
                .iter()
                .any(|(k, _)| k.contains("evil") || k.contains("bad"))
        );
    }

    #[test]
    fn reg_sz_utf16le_encoding_and_decoding_round_trip() {
        assert_eq!(encode_reg_sz_bytes(""), vec![0, 0]);
        assert_eq!(
            decode_reg_sz_bytes(&encode_reg_sz_bytes("")),
            Some(String::new())
        );
        let sample = r#""C:\工具\Iris\iris.exe" "%1""#;
        let encoded = encode_reg_sz_bytes(sample);
        assert!(encoded.ends_with(&[0, 0]));
        assert_eq!(decode_reg_sz_bytes(&encoded), Some(sample.into()));
        // Odd byte slice is rejected; multiple trailing NULs are trimmed.
        assert_eq!(decode_reg_sz_bytes(&[b'a', 0, 0]), None);
        assert_eq!(
            decode_reg_sz_bytes(&[b'a', 0, 0, 0, 0, 0]),
            Some("a".into())
        );
    }

    #[test]
    fn file_association_error_localizes_without_cross_language_leaks() {
        use iris_core::locale::UiLocale;

        let has_cjk = |s: &str| s.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c));
        let samples = [
            FileAssociationError::FinderManaged,
            FileAssociationError::FinderGetInfoOnly,
            FileAssociationError::InvalidExePathUtf8,
            FileAssociationError::InvalidExePathChars,
            FileAssociationError::CurrentExeUnavailable("missing".into()),
            FileAssociationError::OpenSettingsFailed(5),
        ];
        for err in samples {
            let en = err.message(UiLocale::En);
            let zh = err.message(UiLocale::ZhHans);
            assert!(!en.is_empty() && !has_cjk(&en), "CJK leaked in: {en}");
            assert!(has_cjk(&zh), "expected Chinese text in: {zh}");
        }
    }
}
