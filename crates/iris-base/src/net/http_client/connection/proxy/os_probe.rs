//! Best-effort OS desktop proxy configuration discovery (macOS `scutil`, Windows
//! `Internet Settings` registry, Linux KDE `kioslaverc`) cached with a 15s TTL.

use super::{OsProxySnapshot, parse_proxy_endpoint};

pub(super) fn probe_os_system_proxy() -> OsProxySnapshot {
    #[cfg(target_os = "macos")]
    {
        if let Some(snap) = probe_macos_scutil() {
            return snap;
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(snap) = probe_windows_registry() {
            return snap;
        }
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(snap) = probe_linux_kioslaverc() {
            return snap;
        }
    }
    OsProxySnapshot::default()
}

#[cfg(any(target_os = "macos", target_os = "linux", test))]
fn format_host_port_proxy(scheme: &str, host: &str, port: &str) -> String {
    let h = host.trim();
    let p = port.trim();
    if h.contains(':') && !h.starts_with('[') {
        format!("{scheme}://[{h}]:{p}")
    } else {
        format!("{scheme}://{h}:{p}")
    }
}

#[cfg(any(target_os = "macos", test))]
pub(super) fn parse_macos_scutil_output(text: &str) -> OsProxySnapshot {
    let mut kv = std::collections::BTreeMap::new();
    let mut exceptions = Vec::new();
    let mut in_exceptions = false;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.starts_with("ExceptionsList :") {
            in_exceptions = true;
            continue;
        }
        if in_exceptions {
            if line == "}" {
                in_exceptions = false;
            } else if let Some((_, val)) = line.split_once(':') {
                exceptions.push(val.trim());
            }
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            kv.insert(k.trim(), v.trim());
        }
    }
    let build = |en_key: &str, host_key: &str, port_key: &str, scheme: &str| {
        if kv.get(en_key).copied() != Some("1") {
            return None;
        }
        let h = *kv.get(host_key)?;
        let p = *kv.get(port_key)?;
        parse_proxy_endpoint(&format_host_port_proxy(scheme, h, p))
    };
    OsProxySnapshot {
        https: build("HTTPSEnable", "HTTPSProxy", "HTTPSPort", "http"),
        http: build("HTTPEnable", "HTTPProxy", "HTTPPort", "http"),
        socks: build("SOCKSEnable", "SOCKSProxy", "SOCKSPort", "socks5"),
        no_proxy: exceptions.join(","),
    }
}

#[cfg(target_os = "macos")]
fn probe_macos_scutil() -> Option<OsProxySnapshot> {
    let out = std::process::Command::new("/usr/sbin/scutil")
        .arg("--proxy")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    Some(parse_macos_scutil_output(&text))
}

#[cfg(any(target_os = "windows", test))]
fn is_wininet_scheme_prefix(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

#[cfg(any(target_os = "windows", test))]
fn parse_wininet_socks_endpoint(raw: &str) -> Option<super::ProxyEndpoint> {
    let trimmed = raw.trim();
    let normalized = if let Some(rest) = trimmed
        .strip_prefix("socks://")
        .or_else(|| trimmed.strip_prefix("SOCKS://"))
    {
        format!("socks5://{rest}")
    } else if trimmed.contains("://") {
        trimmed.to_owned()
    } else {
        format!("socks5://{trimmed}")
    };
    parse_proxy_endpoint(&normalized)
}

#[cfg(any(target_os = "windows", test))]
pub(super) fn parse_wininet_proxy_settings(
    enabled: u32,
    server: &str,
    bypass: &str,
) -> Option<OsProxySnapshot> {
    if enabled == 0 {
        return None;
    }
    let trimmed_server = server.trim();
    if trimmed_server.is_empty() {
        return None;
    }
    let mut snap = OsProxySnapshot {
        no_proxy: bypass.trim().to_owned(),
        ..OsProxySnapshot::default()
    };
    let mut saw_scheme_entry = false;
    for item in trimmed_server.split(|c: char| c == ';' || c.is_ascii_whitespace()) {
        if item.is_empty() {
            continue;
        }
        if let Some((k, v)) = item.split_once('=')
            && is_wininet_scheme_prefix(k)
        {
            saw_scheme_entry = true;
            if k.eq_ignore_ascii_case("https") {
                let norm = v
                    .strip_prefix("https://")
                    .or_else(|| v.strip_prefix("HTTPS://"))
                    .unwrap_or(v);
                snap.https = parse_proxy_endpoint(norm);
            } else if k.eq_ignore_ascii_case("http") {
                snap.http = parse_proxy_endpoint(v);
            } else if k.eq_ignore_ascii_case("socks") || k.eq_ignore_ascii_case("socks5") {
                snap.socks = parse_wininet_socks_endpoint(v);
            }
        }
    }
    if !saw_scheme_entry {
        let ep = if trimmed_server
            .get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case("socks://"))
        {
            parse_wininet_socks_endpoint(trimmed_server)
        } else {
            parse_proxy_endpoint(trimmed_server)
        };
        if let Some(ep) = ep {
            if ep.proto == super::ProxyProto::Socks5 {
                snap.socks = Some(ep);
            } else {
                snap.https = Some(ep.clone());
                snap.http = Some(ep);
            }
        }
    }
    Some(snap)
}

#[cfg(target_os = "windows")]
fn probe_windows_registry() -> Option<OsProxySnapshot> {
    use std::ptr;
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, REG_DWORD, REG_EXPAND_SZ, REG_SZ, RegCloseKey,
        RegOpenKeyExW, RegQueryValueExW,
    };

    const INTERNET_SETTINGS_SUBKEY: &str =
        r"Software\Microsoft\Windows\CurrentVersion\Internet Settings";

    struct OwnedRegKey(HKEY);
    impl Drop for OwnedRegKey {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is an owned registry key opened via `RegOpenKeyExW`.
                unsafe {
                    RegCloseKey(self.0);
                }
            }
        }
    }

    fn to_wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn read_reg_dword(hkey: HKEY, value_name: &str) -> Option<u32> {
        let name_w = to_wide_null(value_name);
        let mut value_type: u32 = 0;
        let mut data = [0u8; 4];
        let mut byte_len: u32 = data.len() as u32;
        // SAFETY: `name_w` is NUL-terminated UTF-16 and `data` is a 4-byte output buffer.
        let status = unsafe {
            RegQueryValueExW(
                hkey,
                name_w.as_ptr(),
                ptr::null(),
                &mut value_type,
                data.as_mut_ptr(),
                &mut byte_len,
            )
        };
        if status != ERROR_SUCCESS || value_type != REG_DWORD || byte_len != 4 {
            return None;
        }
        Some(u32::from_le_bytes(data))
    }

    fn read_reg_sz(hkey: HKEY, value_name: &str) -> Option<String> {
        let name_w = to_wide_null(value_name);
        let mut value_type: u32 = 0;
        let mut byte_len: u32 = 0;
        // SAFETY: First call queries required byte size with a null output buffer.
        let status = unsafe {
            RegQueryValueExW(
                hkey,
                name_w.as_ptr(),
                ptr::null(),
                &mut value_type,
                ptr::null_mut(),
                &mut byte_len,
            )
        };
        if status != ERROR_SUCCESS
            || !matches!(value_type, REG_SZ | REG_EXPAND_SZ)
            || byte_len > 65_536
        {
            return None;
        }
        if byte_len < 2 {
            return Some(String::new());
        }
        let mut buf = vec![0u8; byte_len as usize];
        // SAFETY: `buf` has exact `byte_len` capacity queried from `RegQueryValueExW`.
        let status = unsafe {
            RegQueryValueExW(
                hkey,
                name_w.as_ptr(),
                ptr::null(),
                &mut value_type,
                buf.as_mut_ptr(),
                &mut byte_len,
            )
        };
        if status != ERROR_SUCCESS
            || !matches!(value_type, REG_SZ | REG_EXPAND_SZ)
            || (byte_len as usize) > buf.len()
        {
            return None;
        }
        let utf16: Vec<u16> = buf[..byte_len as usize]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .take_while(|&u| u != 0)
            .collect();
        String::from_utf16(&utf16).ok()
    }

    let subkey_w = to_wide_null(INTERNET_SETTINGS_SUBKEY);
    let mut hkey: HKEY = ptr::null_mut();
    // SAFETY: Read-only query on `HKCU\...\Internet Settings`.
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey_w.as_ptr(),
            0,
            KEY_QUERY_VALUE,
            &mut hkey,
        )
    };
    if status != ERROR_SUCCESS || hkey.is_null() {
        return None;
    }
    let guard = OwnedRegKey(hkey);
    let enabled = read_reg_dword(guard.0, "ProxyEnable")?;
    if enabled == 0 {
        return None;
    }
    let server = read_reg_sz(guard.0, "ProxyServer")?;
    let bypass = read_reg_sz(guard.0, "ProxyOverride").unwrap_or_default();
    parse_wininet_proxy_settings(enabled, &server, &bypass)
}

#[cfg(target_os = "linux")]
fn probe_linux_kioslaverc() -> Option<OsProxySnapshot> {
    // KDE's proxy file is user-controlled configuration. Keep malformed or
    // unexpectedly large files from turning proxy discovery into an unbounded
    // allocation, while preserving the best-effort probe semantics.
    const MAX_KIOSLAVERC_BYTES: usize = 1024 * 1024;
    let config_dir = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config"))
        })?;
    let text = crate::fs_util::read_regular_utf8_bounded(
        &config_dir.join("kioslaverc"),
        MAX_KIOSLAVERC_BYTES,
    )
    .ok()??;
    let mut in_section = false;
    let mut proxy_type = 0u8;
    let mut https = None;
    let mut http = None;
    let mut socks = None;
    let mut no_proxy = String::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.starts_with('[') {
            in_section = line.eq_ignore_ascii_case("[Proxy Settings]");
            continue;
        }
        if !in_section {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let val = v.trim();
        match k.trim() {
            "ProxyType" => proxy_type = val.parse().unwrap_or(0),
            "httpsProxy" => https = parse_kde_proxy_entry(val, "http"),
            "httpProxy" => http = parse_kde_proxy_entry(val, "http"),
            "socksProxy" => socks = parse_kde_proxy_entry(val, "socks5"),
            "NoProxyFor" => no_proxy = val.to_owned(),
            _ => {}
        }
    }
    if proxy_type != 1 {
        return None;
    }
    Some(OsProxySnapshot {
        https,
        http,
        socks,
        no_proxy,
    })
}

#[cfg(target_os = "linux")]
fn parse_kde_proxy_entry(raw: &str, default_scheme: &str) -> Option<super::ProxyEndpoint> {
    let trimmed = raw.trim();
    if let Some((h, p)) = trimmed.split_once(' ') {
        if h.contains("://") {
            return parse_proxy_endpoint(&format!("{}:{}", h.trim(), p.trim()));
        }
        return parse_proxy_endpoint(&format_host_port_proxy(default_scheme, h, p));
    }
    if trimmed.contains("://") {
        parse_proxy_endpoint(trimmed)
    } else {
        parse_proxy_endpoint(&format!("{default_scheme}://{trimmed}"))
    }
}
